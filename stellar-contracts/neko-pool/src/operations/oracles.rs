use soroban_fixed_point_math::SorobanFixedPoint;
use soroban_sdk::{Address, Env, Symbol};

use crate::common::error::Error;
use crate::common::events::Events;
use crate::common::storage::Storage;
use crate::common::types::{AssetType, OracleConfig, PriceData};
use crate::neko_oracle::{self, Asset};

/// Oracle integration for fetching prices
pub struct Oracles;

impl Oracles {
    /// Get an RWA token price from the RWA Oracle, validated against the token's
    /// per-asset [`OracleConfig`] and circuit breaker. The config/breaker are keyed by
    /// the collateral token address.
    pub fn get_rwa_price(env: &Env, neko_token: &Address) -> Result<PriceData, Error> {
        let oracle_client = neko_oracle::Client::new(env, &Storage::get_neko_oracle(env));

        // The oracle maps the token contract address to its SEP-40 asset symbol.
        let pegged_asset = oracle_client.get_asset_id_from_token(neko_token);

        let data = oracle_client
            .lastprice(&Asset::Other(pegged_asset))
            .ok_or(Error::OraclePriceFetchFailed)?;

        Self::validate(env, Some(neko_token), data.price, data.timestamp)
    }

    /// Get a crypto asset price from the Reflector Oracle, validated against the asset's
    /// per-asset [`OracleConfig`] and circuit breaker. The breaker is keyed by the asset's
    /// registered token contract address; assets without one are validated against the
    /// global default config but cannot carry a persistent breaker.
    pub fn get_crypto_price(env: &Env, asset: &Symbol) -> Result<PriceData, Error> {
        // Both oracles share the same SEP-40 interface, so the generated client is reused.
        let oracle_client = neko_oracle::Client::new(env, &Storage::get_reflector_oracle(env));

        let data = oracle_client
            .lastprice(&Asset::Other(asset.clone()))
            .ok_or(Error::OraclePriceFetchFailed)?;

        let key = Storage::get_token_contract(env, asset);
        Self::validate(env, key.as_ref(), data.price, data.timestamp)
    }

    /// Validate a fresh reading for `key`, honouring its config and circuit breaker.
    /// Returns the price on success; `Err` (which reverts the caller) when the breaker is
    /// already tripped or any configured check fails. Refreshes the deviation baseline on
    /// healthy readings when deviation checking is enabled.
    fn validate(
        env: &Env,
        key: Option<&Address>,
        price: i128,
        timestamp: u64,
    ) -> Result<PriceData, Error> {
        if let Some(k) = key
            && Storage::is_circuit_breaker_tripped(env, k)
        {
            return Err(Error::OracleCircuitBreakerTripped);
        }

        let config = match key {
            Some(k) => Storage::get_oracle_config(env, k),
            None => Storage::get_default_oracle_config(env),
        };

        if let Some(err) = Self::evaluate(env, &config, key, price, timestamp) {
            return Err(err);
        }

        if config.deviation_threshold_bps > 0
            && let Some(k) = key
        {
            Storage::set_last_oracle_price(env, k, price);
        }

        Ok(PriceData { price, timestamp })
    }

    /// Pure health check: returns the first violation found, or `None` when healthy.
    /// Only reads storage (last accepted price for the deviation check).
    fn evaluate(
        env: &Env,
        config: &OracleConfig,
        key: Option<&Address>,
        price: i128,
        timestamp: u64,
    ) -> Option<Error> {
        if price <= 0 {
            return Some(Error::InvalidOraclePrice);
        }
        if timestamp + config.max_age_seconds < env.ledger().timestamp() {
            return Some(Error::StaleOraclePrice);
        }
        if config.min_confidence > 0 && price < config.min_confidence {
            return Some(Error::OracleConfidenceTooLow);
        }
        if config.deviation_threshold_bps > 0
            && let Some(k) = key
            && let Some(last) = Storage::get_last_oracle_price(env, k)
            && last > 0
        {
            let diff = (price - last).abs();
            let bps = diff.checked_mul(10_000).map(|x| x / last).unwrap_or(i128::MAX);
            if bps > config.deviation_threshold_bps as i128 {
                return Some(Error::OraclePriceDeviationTooHigh);
            }
        }
        None
    }

    /// Keeper entry: re-check an RWA feed and persist a breaker trip if it is unhealthy.
    /// Returns `true` when healthy. Never reverts on an unhealthy feed, so the trip sticks.
    pub fn refresh_rwa_oracle(env: &Env, neko_token: &Address) -> bool {
        let oracle_client = neko_oracle::Client::new(env, &Storage::get_neko_oracle(env));
        let pegged_asset = oracle_client.get_asset_id_from_token(neko_token);
        match oracle_client.lastprice(&Asset::Other(pegged_asset)) {
            Some(data) => Self::apply_health_check(env, neko_token, data.price, data.timestamp),
            None => {
                Self::trip(env, neko_token, 0);
                false
            }
        }
    }

    /// Keeper entry: re-check a crypto feed and persist a breaker trip if it is unhealthy.
    /// Returns `true` when healthy (or when the asset has no token contract to key on).
    pub fn refresh_crypto_oracle(env: &Env, asset: &Symbol) -> bool {
        let key = match Storage::get_token_contract(env, asset) {
            Some(k) => k,
            None => return true,
        };
        let oracle_client = neko_oracle::Client::new(env, &Storage::get_reflector_oracle(env));
        match oracle_client.lastprice(&Asset::Other(asset.clone())) {
            Some(data) => Self::apply_health_check(env, &key, data.price, data.timestamp),
            None => {
                Self::trip(env, &key, 0);
                false
            }
        }
    }

    fn apply_health_check(env: &Env, key: &Address, price: i128, timestamp: u64) -> bool {
        let config = Storage::get_oracle_config(env, key);
        match Self::evaluate(env, &config, Some(key), price, timestamp) {
            Some(err) => {
                Self::trip(env, key, Self::reason_code(err));
                false
            }
            None => {
                if config.deviation_threshold_bps > 0 {
                    Storage::set_last_oracle_price(env, key, price);
                }
                true
            }
        }
    }

    fn trip(env: &Env, key: &Address, reason: u32) {
        Storage::set_circuit_breaker(env, key, true);
        Events::circuit_breaker_tripped(env, key, reason);
    }

    fn reason_code(err: Error) -> u32 {
        match err {
            Error::StaleOraclePrice => 2,
            Error::OracleConfidenceTooLow => 3,
            Error::OraclePriceDeviationTooHigh => 4,
            _ => 1,
        }
    }

    /// Get price with decimals from RWA Oracle
    pub fn get_rwa_price_with_decimals(
        env: &Env,
        neko_token: &Address,
    ) -> Result<(i128, u32), Error> {
        let price_data = Self::get_rwa_price(env, neko_token)?;

        let oracle_client = neko_oracle::Client::new(env, &Storage::get_neko_oracle(env));

        // Get decimals from oracle (SEP-40 compatible)
        let decimals = oracle_client.decimals();

        Ok((price_data.price, decimals))
    }

    /// Get price with decimals from Reflector Oracle
    pub fn get_crypto_price_with_decimals(env: &Env, asset: &Symbol) -> Result<(i128, u32), Error> {
        let price_data = Self::get_crypto_price(env, asset)?;

        let oracle_client = neko_oracle::Client::new(env, &Storage::get_reflector_oracle(env));

        // Get decimals from Reflector Oracle (SEP-40 compatible)
        let decimals = oracle_client.decimals();

        Ok((price_data.price, decimals))
    }

    /// Get price for a lending asset, routing to the correct oracle based on AssetType.
    /// Crypto assets use the Reflector oracle; Rwa assets use the RWA oracle.
    pub fn get_price_for_lending_asset(env: &Env, asset: &Symbol) -> Result<(i128, u32), Error> {
        match Storage::get_asset_type(env, asset) {
            AssetType::Crypto => Self::get_crypto_price_with_decimals(env, asset),
            AssetType::Rwa => {
                let token_addr =
                    Storage::get_token_contract(env, asset).ok_or(Error::TokenContractNotSet)?;
                Self::get_rwa_price_with_decimals(env, &token_addr)
            }
        }
    }

    /// Get price for a collateral token, routing to the correct oracle based on AssetType.
    /// Rwa collateral uses the RWA oracle; Crypto collateral uses the Reflector oracle.
    pub fn get_price_for_collateral(env: &Env, token: &Address) -> Result<(i128, u32), Error> {
        match Storage::get_collateral_asset_type(env, token) {
            AssetType::Rwa => Self::get_rwa_price_with_decimals(env, token),
            AssetType::Crypto => {
                let symbol =
                    Storage::get_collateral_symbol(env, token).ok_or(Error::TokenContractNotSet)?;
                Self::get_crypto_price_with_decimals(env, &symbol)
            }
        }
    }

    /// Get RWA oracle decimals once — call before loops to avoid one cross-contract call per iteration
    pub fn get_neko_oracle_decimals(env: &Env) -> u32 {
        neko_oracle::Client::new(env, &Storage::get_neko_oracle(env)).decimals()
    }

    /// Get Reflector oracle decimals once — call before loops to avoid one cross-contract call per iteration
    pub fn get_reflector_oracle_decimals(env: &Env) -> u32 {
        neko_oracle::Client::new(env, &Storage::get_reflector_oracle(env)).decimals()
    }

    /// Like get_price_for_collateral but accepts pre-fetched oracle decimals.
    /// Use in loops paired with get_neko_oracle_decimals/get_reflector_oracle_decimals
    /// to avoid one oracle.decimals() cross-contract call per collateral item.
    pub fn get_price_for_collateral_cached(
        env: &Env,
        token: &Address,
        neko_oracle_decimals: u32,
        reflector_oracle_decimals: u32,
    ) -> Result<(i128, u32), Error> {
        match Storage::get_collateral_asset_type(env, token) {
            AssetType::Rwa => {
                let price_data = Self::get_rwa_price(env, token)?;
                Ok((price_data.price, neko_oracle_decimals))
            }
            AssetType::Crypto => {
                let symbol = Storage::get_collateral_symbol(env, token)
                    .ok_or(Error::TokenContractNotSet)?;
                let price_data = Self::get_crypto_price(env, &symbol)?;
                Ok((price_data.price, reflector_oracle_decimals))
            }
        }
    }

    /// Notional **USD value** used for collateral limits, health factor, and borrow checks.
    ///
    /// - `amount`: token amount in the asset’s on-chain unit (same units the pool uses for balances).
    /// - `price`: SEP-40 last price; scaled by `10^price_decimals` per 1.0 unit of the asset in USD terms.
    /// - `_asset_decimals`: reserved (token vs oracle decimal alignment is handled at integration; pass `0`).
    ///
    /// **Formula:** `floor(amount × price / 10^price_decimals)` via [`SorobanFixedPoint::fixed_mul_floor`]
    /// so the division matches the rest of the pool’s fixed-point helpers (truncates toward −∞; for
    /// positive amounts this matches integer division).
    pub fn calculate_usd_value(
        env: &Env,
        amount: i128,
        price: i128,
        _asset_decimals: u32,
        price_decimals: u32,
    ) -> Result<i128, Error> {
        if amount == 0 || price <= 0 {
            return Ok(0);
        }
        let scale = Self::ten_pow(price_decimals)?;
        Ok(amount.fixed_mul_floor(env, &price, &scale))
    }

    /// `10^exp` as `i128` for oracle price scales (SEP-40 decimals are small).
    fn ten_pow(exp: u32) -> Result<i128, Error> {
        if exp > 38 {
            return Err(Error::ArithmeticError);
        }
        Ok(10i128.pow(exp))
    }
}
