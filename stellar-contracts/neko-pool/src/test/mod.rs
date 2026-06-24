#![cfg(test)]
extern crate std;

use crate::common::types::{AssetType, InterestRateParams, OracleConfig, PoolInitConfig, PoolState};
use crate::neko_oracle;
use crate::{Error, LendingContract, LendingContractClient};
use soroban_sdk::{
    Address, Env, Symbol, symbol_short, testutils::Address as _, testutils::Ledger, vec,
};

// Helper: Create a test oracle contract
fn create_oracle(e: &Env) -> (neko_oracle::Client<'_>, Address) {
    let asset_nvda = neko_oracle::Asset::Other(Symbol::new(e, "NVDA"));
    let asset_usdc = neko_oracle::Asset::Other(Symbol::new(e, "USDC"));
    let assets = vec![e, asset_nvda.clone(), asset_usdc.clone()];
    let admin = Address::generate(e);

    let contract_address = e.register(
        neko_oracle::WASM,
        (
            admin.clone(),
            assets.clone(),
            asset_usdc.clone(),
            14u32,
            300u32,
        ),
    );

    let client = neko_oracle::Client::new(e, &contract_address);

    (client, contract_address)
}

/// Default fee params used across pool unit tests (7 decimals).
pub(crate) fn default_pool_init_rates() -> (u32, u32, u32, u32) {
    (
        500_000,   // backstop_take_rate: 5%
        1_000_000, // reserve_factor: 10%
        40_000,    // origination_fee_rate: 0.4%
        100_000,   // liquidation_fee_rate: 1%
    )
}

// Helper: same deploy path as `neko-factory` (`deploy_v2` with `PoolInitConfig`).
fn create_lending_contract(
    e: &Env,
    admin: Address,
    neko_oracle: Address,
    reflector_oracle: Address,
) -> LendingContractClient<'_> {
    e.mock_all_auths();
    let treasury = Address::generate(e);
    let (bstop, res, orig, liq) = default_pool_init_rates();
    let config = PoolInitConfig {
        admin,
        treasury,
        neko_oracle,
        reflector_oracle,
        backstop_take_rate: bstop,
        reserve_factor: res,
        origination_fee_rate: orig,
        liquidation_fee_rate: liq,
    };
    let contract_id = e.register(LendingContract, (config,));
    LendingContractClient::new(e, &contract_id)
}

// Helper: Create default interest rate params (all values use 7 decimals)
fn default_interest_params() -> InterestRateParams {
    InterestRateParams {
        target_util: 7_500_000, // 75%
        max_util: 9_500_000,    // 95%
        r_base: 100_000,        // 1%
        r_one: 500_000,         // 5%
        r_two: 5_000_000,       // 50%
        r_three: 15_000_000,    // 150%
        reactivity: 200,        // 0.00002
        l_factor: 10_000_000,   // 1.0 (no scaling)
        supply_cap: 0,          // unlimited
        enabled: true,
    }
}

#[test]
fn test_initialization() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    // Check pool state (should be OnIce initially)
    let state = client.get_pool_state();
    assert_eq!(state, PoolState::OnIce);
}

#[test]
fn test_set_interest_rate_params() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");
    let params = default_interest_params();

    client.queue_set_reserve_params(&usdc, &params);
    client.apply_queued_reserve_params(&usdc);
}

#[test]
fn test_set_pool_state() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    // Change to Active
    client.set_pool_state(&PoolState::Active);
    assert_eq!(client.get_pool_state(), PoolState::Active);

    // Change to Frozen
    client.set_pool_state(&PoolState::Frozen);
    assert_eq!(client.get_pool_state(), PoolState::Frozen);
}

#[test]
fn test_collateral_factor() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let neko_token = Address::generate(&env);
    let factor = 7_500_000; // 75% (7 decimals)

    // Set collateral factor — RWA token uses RWA oracle
    client.set_collateral_factor(&neko_token, &factor, &AssetType::Rwa, &symbol_short!("NVDA"));

    // Get collateral factor
    let retrieved_factor = client.get_collateral_factor(&neko_token);
    assert_eq!(retrieved_factor, factor);
}

#[test]
fn test_pool_balance() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");

    // Queue and apply params while pool is still OnIce (no timelock)
    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Set pool to Active
    client.set_pool_state(&PoolState::Active);

    // Note: In a real test, you'd need to create token contracts and transfer tokens
    // For now, we just test that the function exists and pool balance is accessible
    let pool_balance = client.get_pool_balance(&usdc);
    assert_eq!(pool_balance, 0); // Initially zero
}

#[test]
fn test_b_token_rate() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");

    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Initial rate should be 1:1 (1e12 = SCALAR_12)
    let initial_rate = client.get_b_token_rate(&usdc);
    assert_eq!(initial_rate, 1_000_000_000_000);
}

#[test]
fn test_d_token_rate() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");

    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Initial rate should be 1:1 (1e12 = SCALAR_12)
    let initial_rate = client.get_d_token_rate(&usdc);
    assert_eq!(initial_rate, 1_000_000_000_000);
}

#[test]
fn test_b_token_supply() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");

    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Initial supply should be zero
    let initial_supply = client.get_b_token_supply(&usdc);
    assert_eq!(initial_supply, 0);
}

// ========== Bad Debt Auction Tests ==========

#[test]
fn test_has_bad_debt_no_cdp() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    // A user without CDP should not have bad debt
    let borrower = Address::generate(&env);
    let has_bad_debt = client.has_bad_debt(&borrower);
    assert!(!has_bad_debt);
}

#[test]
fn test_accumulated_interest_initial() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");
    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Initial accumulated interest should be zero
    let accumulated = client.get_accumulated_interest(&usdc);
    assert_eq!(accumulated, 0);
}

#[test]
fn test_can_create_interest_auction_no_interest() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");
    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Should not be able to create auction without enough accumulated interest
    let can_create = client.can_create_interest_auction(&usdc);
    assert!(!can_create);
}

#[test]
#[should_panic(expected = "Error(Contract, #62)")] // AuctionNotActive
fn test_create_interest_auction_insufficient_interest() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let usdc = symbol_short!("USDC");
    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);

    // Try to create interest auction without enough interest - should panic
    client.create_interest_auction(&usdc);
}

#[test]
#[should_panic(expected = "Error(Contract, #60)")] // CDPNotInsolvent
fn test_create_bad_debt_auction_no_cdp() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let borrower = Address::generate(&env);
    let usdc = symbol_short!("USDC");

    // Try to create bad debt auction for user without CDP - should panic
    client.create_bad_debt_auction(&borrower, &usdc);
}

#[test]
#[should_panic(expected = "Error(Contract, #61)")] // AuctionNotFound
fn test_fill_bad_debt_auction_not_found() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let bidder = Address::generate(&env);

    // Try to fill non-existent auction - should panic
    client.fill_bad_debt_auction(&999u32, &bidder, &1000i128);
}

#[test]
#[should_panic(expected = "Error(Contract, #61)")] // AuctionNotFound
fn test_fill_interest_auction_not_found() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    let bidder = Address::generate(&env);
    let usdc = symbol_short!("USDC");
    let fill_percent = 5_000_000i128; // 50% (7 decimals)

    // Try to fill non-existent auction - should panic
    client.fill_interest_auction(&999u32, &bidder, &usdc, &fill_percent);
}

#[test]
fn test_backstop_token_setup() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (_, neko_oracle) = create_oracle(&env);
    let (_, reflector_oracle) = create_oracle(&env);

    let client = create_lending_contract(&env, admin.clone(), neko_oracle, reflector_oracle);

    // Set backstop token
    let backstop_token = Address::generate(&env);
    client.set_backstop_token(&backstop_token);

    // Set token contract for USDC
    let usdc = symbol_short!("USDC");
    let usdc_token = Address::generate(&env);
    client.set_token_contract(&usdc, &usdc_token, &AssetType::Crypto);

    // Verify pool is configured correctly
    assert_eq!(client.get_pool_state(), PoolState::OnIce);
}

// ========== Oracle Config & Circuit Breaker Tests ==========

fn set_time(env: &Env, timestamp: u64) {
    env.ledger().with_mut(|li| li.timestamp = timestamp);
}

/// Spin up a pool wired to a reflector oracle, with a registered USDC crypto asset.
/// Returns (pool client, reflector oracle client, USDC symbol, USDC token address).
fn setup_crypto_pool(
    env: &Env,
) -> (
    LendingContractClient<'_>,
    neko_oracle::Client<'_>,
    Symbol,
    Address,
) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let (_, neko_oracle_addr) = create_oracle(env);
    let (reflector, reflector_addr) = create_oracle(env);

    let client = create_lending_contract(env, admin, neko_oracle_addr, reflector_addr);

    let usdc = symbol_short!("USDC");
    let usdc_token = Address::generate(env);
    client.set_token_contract(&usdc, &usdc_token, &AssetType::Crypto);

    (client, reflector, usdc, usdc_token)
}

fn usdc_asset(env: &Env) -> neko_oracle::Asset {
    neko_oracle::Asset::Other(Symbol::new(env, "USDC"))
}

#[test]
fn test_oracle_config_set_and_get() {
    let env = Env::default();
    let (client, _reflector, _usdc, usdc_token) = setup_crypto_pool(&env);

    let config = OracleConfig {
        max_age_seconds: 3600,
        min_confidence: 50,
        deviation_threshold_bps: 1000,
    };
    client.set_oracle_config(&usdc_token, &config);

    let fetched = client.get_oracle_config(&usdc_token);
    assert_eq!(fetched.max_age_seconds, 3600);
    assert_eq!(fetched.min_confidence, 50);
    assert_eq!(fetched.deviation_threshold_bps, 1000);
}

#[test]
fn test_unconfigured_asset_uses_default_config() {
    let env = Env::default();
    let (client, _reflector, _usdc, usdc_token) = setup_crypto_pool(&env);

    // No explicit config -> 7-day staleness default, checks disabled.
    let fetched = client.get_oracle_config(&usdc_token);
    assert_eq!(fetched.max_age_seconds, 7 * 24 * 60 * 60);
    assert_eq!(fetched.min_confidence, 0);
    assert_eq!(fetched.deviation_threshold_bps, 0);
}

#[test]
fn test_fresh_price_is_healthy() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 3600,
            min_confidence: 0,
            deviation_threshold_bps: 0,
        },
    );

    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000);

    set_time(&env, 1000 + 1800); // within the 1h window
    assert!(client.refresh_crypto_oracle(&usdc));
    assert!(!client.is_circuit_breaker_tripped(&usdc_token));
}

#[test]
fn test_stale_price_trips_breaker() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 3600,
            min_confidence: 0,
            deviation_threshold_bps: 0,
        },
    );

    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000);

    set_time(&env, 1000 + 3601); // just past the 1h window
    assert!(!client.refresh_crypto_oracle(&usdc));
    assert!(client.is_circuit_breaker_tripped(&usdc_token));
}

#[test]
fn test_low_confidence_trips_breaker() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    // Reading must be >= 1000 to be trusted.
    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 1_000_000,
            min_confidence: 1000,
            deviation_threshold_bps: 0,
        },
    );

    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000); // below floor

    assert!(!client.refresh_crypto_oracle(&usdc));
    assert!(client.is_circuit_breaker_tripped(&usdc_token));
}

#[test]
fn test_deviation_threshold_trips_breaker() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    // Allow at most a 10% move versus the last accepted price.
    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 1_000_000,
            min_confidence: 0,
            deviation_threshold_bps: 1000,
        },
    );

    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000);
    assert!(client.refresh_crypto_oracle(&usdc)); // establishes baseline
    assert!(!client.is_circuit_breaker_tripped(&usdc_token));

    set_time(&env, 2000);
    reflector.set_asset_price(&usdc_asset(&env), &200, &2000); // +100%
    assert!(!client.refresh_crypto_oracle(&usdc));
    assert!(client.is_circuit_breaker_tripped(&usdc_token));
}

#[test]
fn test_admin_reset_clears_breaker() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 3600,
            min_confidence: 0,
            deviation_threshold_bps: 0,
        },
    );

    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000);
    set_time(&env, 1000 + 3601);
    assert!(!client.refresh_crypto_oracle(&usdc));
    assert!(client.is_circuit_breaker_tripped(&usdc_token));

    client.reset_circuit_breaker(&usdc_token);
    assert!(!client.is_circuit_breaker_tripped(&usdc_token));
}

#[test]
fn test_borrow_rejected_when_breaker_tripped_then_restored_after_reset() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    // Enable the reserve and open the pool.
    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);
    client.set_pool_state(&PoolState::Active);

    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 3600,
            min_confidence: 0,
            deviation_threshold_bps: 0,
        },
    );

    // Trip the breaker with a stale reading.
    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000);
    set_time(&env, 1000 + 3601);
    assert!(!client.refresh_crypto_oracle(&usdc));

    let borrower = Address::generate(&env);
    assert_eq!(
        client.try_borrow(&borrower, &usdc, &1000),
        Err(Ok(Error::OracleCircuitBreakerTripped))
    );

    // Admin clears the breaker and a fresh price is published.
    client.reset_circuit_breaker(&usdc_token);
    set_time(&env, 8000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &8000);

    // Borrow no longer blocked by the breaker and the fresh price validates; it now
    // fails deeper in the flow (empty pool) rather than on the oracle gate.
    assert_eq!(
        client.try_borrow(&borrower, &usdc, &1000),
        Err(Ok(Error::InsufficientPoolBalance))
    );
}

#[test]
fn test_borrow_rejects_stale_price_via_per_asset_config() {
    let env = Env::default();
    let (client, reflector, usdc, usdc_token) = setup_crypto_pool(&env);

    client.queue_set_reserve_params(&usdc, &default_interest_params());
    client.apply_queued_reserve_params(&usdc);
    client.set_pool_state(&PoolState::Active);

    // 1h staleness window — far stricter than the legacy 7-day constant.
    client.set_oracle_config(
        &usdc_token,
        &OracleConfig {
            max_age_seconds: 3600,
            min_confidence: 0,
            deviation_threshold_bps: 0,
        },
    );

    set_time(&env, 1000);
    reflector.set_asset_price(&usdc_asset(&env), &100, &1000);
    set_time(&env, 1000 + 3601); // stale under 1h, fresh under the old 7-day rule

    // Breaker is NOT tripped here; the price-path validation rejects the stale read.
    let borrower = Address::generate(&env);
    assert_eq!(
        client.try_borrow(&borrower, &usdc, &1000),
        Err(Ok(Error::StaleOraclePrice))
    );
}
