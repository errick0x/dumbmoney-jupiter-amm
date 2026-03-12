//! Jupiter AMM adapter for DumbMoney bonding curve
//!
//! Integrates DumbMoney's bonding curve with Jupiter's routing engine,
//! enabling all Jupiter-powered trading bots (Trojan, BonkBot, Photon, etc.)
//! to trade bonding curve tokens before Raydium graduation.
//!
//! Each TokenConfig PDA = one "pool" (SOL <-> Token).
//! Only active during bonding curve phase (status == 0).
//! After graduation to Raydium, Jupiter routes via Raydium natively.
//!
//! ## Integration Steps
//! 1. Jupiter adds two Swap variants to jupiter-amm-interface:
//!    - `DumbMoneyBuy { sol_amount: u64, min_tokens_out: u64 }`
//!    - `DumbMoneySell { token_amount: u64, min_sol_out: u64 }`
//! 2. This adapter is registered in jupiter-amm-implementation
//! 3. Jupiter's indexer discovers TokenConfig accounts owned by our program
//! 4. All Jupiter-powered bots can trade bonding curve tokens

use jupiter_amm_interface::{
    AccountProvider, AmmContext, AmmError, AmmLabel, KeyedAccount, Quote, QuoteParams,
    SwapAndAccountMetas, SwapParams,
};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use solana_account::ReadableAccount;
use solana_instruction::AccountMeta;
use solana_pubkey::{pubkey, Pubkey};

// =============================================================================
// Constants
// =============================================================================

/// DumbMoney program ID
const PROGRAM_ID: Pubkey = pubkey!("2igBCBf2ne3CSnnaM9GdJimkpvuKof8NNBfL5DHkoVPr");

/// Token-2022 program ID
const TOKEN_2022_PROGRAM_ID: Pubkey = pubkey!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");

/// Associated Token Program ID
const ASSOCIATED_TOKEN_PROGRAM_ID: Pubkey =
    pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");

/// Native SOL mint (WSOL)
const SOL_MINT: Pubkey = pubkey!("So11111111111111111111111111111111111111112");

/// System Program ID
const SYSTEM_PROGRAM_ID: Pubkey = pubkey!("11111111111111111111111111111111");

/// Bonding curve constants (must match on-chain program)
const VIRTUAL_SOL_RESERVES: u64 = 30_000_000_000; // 30 SOL in lamports
const VIRTUAL_TOKEN_RESERVES: u64 = 1_073_000_000_000_000_000; // 1.073B tokens (9 decimals)
const BONDING_CURVE_TOKENS: u64 = 800_000_000_000_000_000; // 800M tokens for sale (80%)

// =============================================================================
// On-chain state deserialization (manual byte parsing)
// =============================================================================

/// Compute Anchor account discriminator: sha256("account:<Name>")[0..8]
fn account_discriminator(name: &str) -> [u8; 8] {
    let mut hasher = Sha256::new();
    hasher.update(format!("account:{}", name).as_bytes());
    let hash = hasher.finalize();
    let mut disc = [0u8; 8];
    disc.copy_from_slice(&hash[..8]);
    disc
}

/// Compute Anchor instruction discriminator: sha256("global:<name>")[0..8]
fn instruction_discriminator(name: &str) -> [u8; 8] {
    let mut hasher = Sha256::new();
    hasher.update(format!("global:{}", name).as_bytes());
    let hash = hasher.finalize();
    let mut disc = [0u8; 8];
    disc.copy_from_slice(&hash[..8]);
    disc
}

/// Read a Pubkey (32 bytes) from data at offset
fn read_pubkey(data: &[u8], offset: usize) -> Result<Pubkey, AmmError> {
    if data.len() < offset + 32 {
        return Err(AmmError::Custom("data too short for Pubkey".into()));
    }
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&data[offset..offset + 32]);
    Ok(Pubkey::from(bytes))
}

/// Read a u64 (8 bytes LE) from data at offset
fn read_u64(data: &[u8], offset: usize) -> Result<u64, AmmError> {
    if data.len() < offset + 8 {
        return Err(AmmError::Custom("data too short for u64".into()));
    }
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&data[offset..offset + 8]);
    Ok(u64::from_le_bytes(bytes))
}

/// Read a u16 (2 bytes LE) from data at offset
fn read_u16(data: &[u8], offset: usize) -> Result<u16, AmmError> {
    if data.len() < offset + 2 {
        return Err(AmmError::Custom("data too short for u16".into()));
    }
    let mut bytes = [0u8; 2];
    bytes.copy_from_slice(&data[offset..offset + 2]);
    Ok(u16::from_le_bytes(bytes))
}

/// Read a u8 from data at offset
fn read_u8(data: &[u8], offset: usize) -> Result<u8, AmmError> {
    if data.len() <= offset {
        return Err(AmmError::Custom("data too short for u8".into()));
    }
    Ok(data[offset])
}

/// Read a bool from data at offset
fn read_bool(data: &[u8], offset: usize) -> Result<bool, AmmError> {
    Ok(read_u8(data, offset)? != 0)
}

/// Parsed TokenConfig fields we need for the adapter.
/// On-chain layout (after 8-byte Anchor discriminator):
///   0: token_id (u64, 8)
///   8: mint (Pubkey, 32)
///  40: creator (Pubkey, 32)
///  72: name ([u8; 32], 32)
/// 104: symbol ([u8; 10], 10)
/// 114: uri ([u8; 200], 200)
/// 314: reflection_bps (u16, 2)
/// 316: burn_bps (u16, 2)
/// 318: creator_fee_bps (u16, 2)
/// 320: creator_reflection_bps (u16, 2)
/// 322: status (u8, 1)
/// 323: total_supply (u64, 8)
/// 331: circulating_supply (u64, 8)
/// 339: sol_reserves (u64, 8)
/// 347: reflection_pool (u64, 8)
/// 355: total_shares (u64, 8)
/// 363: total_burned (u64, 8)
/// 371: creator_reflection_earned (u64, 8)
/// 379: created_at (i64, 8)
/// 387: graduated_at (i64, 8)
/// 395: first_buy_fee_paid (bool, 1)
/// 396: bump (u8, 1)
/// 397: reward_per_token_stored (u64, 8)
/// 405: fee_wallet (Pubkey, 32)
/// 437: nft_count (u64, 8)
struct TokenConfigFields {
    token_id: u64,
    mint: Pubkey,
    creator: Pubkey,
    reflection_bps: u16,
    burn_bps: u16,
    creator_fee_bps: u16,
    status: u8,
    circulating_supply: u64,
    sol_reserves: u64,
    total_shares: u64,
    first_buy_fee_paid: bool,
    bump: u8,
    fee_wallet: Pubkey,
}

fn parse_token_config(data: &[u8]) -> Result<TokenConfigFields, AmmError> {
    // Verify discriminator
    if data.len() < 8 {
        return Err(AmmError::Custom("TokenConfig data too short".into()));
    }
    let expected = account_discriminator("TokenConfig");
    if data[..8] != expected {
        return Err(AmmError::Custom(format!(
            "TokenConfig discriminator mismatch: expected {:?}, got {:?}",
            expected,
            &data[..8]
        )));
    }

    // Skip discriminator, parse fields at offsets
    let d = &data[8..]; // data after discriminator

    Ok(TokenConfigFields {
        token_id: read_u64(d, 0)?,
        mint: read_pubkey(d, 8)?,
        creator: read_pubkey(d, 40)?,
        reflection_bps: read_u16(d, 314)?,
        burn_bps: read_u16(d, 316)?,
        creator_fee_bps: read_u16(d, 318)?,
        status: read_u8(d, 322)?,
        circulating_supply: read_u64(d, 331)?,
        sol_reserves: read_u64(d, 339)?,
        total_shares: read_u64(d, 355)?,
        first_buy_fee_paid: read_bool(d, 395)?,
        bump: read_u8(d, 396)?,
        fee_wallet: read_pubkey(d, 405)?,
    })
}

/// Parsed GlobalConfig fields we need.
/// On-chain layout (after 8-byte discriminator):
///   0: admin (Pubkey, 32)
///  32: fee_vault (Pubkey, 32)
///  64: platform_fee_bps (u16, 2)
///  66: graduation_mcap (u64, 8)
///  74: graduation_fee (u64, 8)
///  82: first_buy_fee (u64, 8)
struct GlobalConfigFields {
    fee_vault: Pubkey,
    platform_fee_bps: u16,
    graduation_mcap: u64,
    first_buy_fee: u64,
}

fn parse_global_config(data: &[u8]) -> Result<GlobalConfigFields, AmmError> {
    if data.len() < 8 {
        return Err(AmmError::Custom("GlobalConfig data too short".into()));
    }
    let expected = account_discriminator("GlobalConfig");
    if data[..8] != expected {
        return Err(AmmError::Custom("GlobalConfig discriminator mismatch".into()));
    }

    let d = &data[8..];

    Ok(GlobalConfigFields {
        fee_vault: read_pubkey(d, 32)?,
        platform_fee_bps: read_u16(d, 64)?,
        graduation_mcap: read_u64(d, 66)?,
        first_buy_fee: read_u64(d, 82)?,
    })
}

// =============================================================================
// Bonding Curve Math
// =============================================================================

/// Calculate tokens out for a given SOL input (buy direction).
/// Uses constant product formula (x * y = k) with virtual reserves.
fn calculate_tokens_out(sol_in: u64, real_sol_reserves: u64, tokens_remaining: u64) -> u64 {
    let virtual_sol = VIRTUAL_SOL_RESERVES as u128 + real_sol_reserves as u128;

    let tokens_sold = BONDING_CURVE_TOKENS.saturating_sub(tokens_remaining);
    let virtual_tokens = (VIRTUAL_TOKEN_RESERVES as u128).saturating_sub(tokens_sold as u128);

    if virtual_tokens == 0 {
        return 0;
    }

    let k = virtual_sol * virtual_tokens;
    let new_virtual_sol = virtual_sol + sol_in as u128;

    if new_virtual_sol == 0 {
        return 0;
    }

    let new_virtual_tokens = k / new_virtual_sol;
    let tokens_out = virtual_tokens.saturating_sub(new_virtual_tokens);

    tokens_out as u64
}

/// Calculate SOL out for a given token input (sell direction).
/// Uses constant product formula (x * y = k) with virtual reserves.
fn calculate_sol_out(tokens_in: u64, real_sol_reserves: u64, tokens_remaining: u64) -> u64 {
    let virtual_sol = VIRTUAL_SOL_RESERVES as u128 + real_sol_reserves as u128;

    let tokens_sold = BONDING_CURVE_TOKENS.saturating_sub(tokens_remaining);
    let virtual_tokens = (VIRTUAL_TOKEN_RESERVES as u128).saturating_sub(tokens_sold as u128);
    let virtual_tokens = if virtual_tokens == 0 { 1 } else { virtual_tokens };

    let k = virtual_sol * virtual_tokens;
    let new_virtual_tokens = virtual_tokens + tokens_in as u128;

    if new_virtual_tokens == 0 {
        return 0;
    }

    let new_virtual_sol = k / new_virtual_tokens;
    virtual_sol.saturating_sub(new_virtual_sol) as u64
}

// =============================================================================
// PDA Derivation Helpers
// =============================================================================

fn derive_global_config() -> (Pubkey, u8) {
    Pubkey::find_program_address(&[b"config"], &PROGRAM_ID)
}

fn derive_sol_vault(token_id: u64) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[b"sol_vault", &token_id.to_le_bytes()], &PROGRAM_ID)
}

fn derive_holder_account(token_config_key: &Pubkey, user: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[b"holder", token_config_key.as_ref(), user.as_ref()],
        &PROGRAM_ID,
    )
}

fn derive_ata(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
    let (ata, _) = Pubkey::find_program_address(
        &[
            owner.as_ref(),
            TOKEN_2022_PROGRAM_ID.as_ref(),
            mint.as_ref(),
        ],
        &ASSOCIATED_TOKEN_PROGRAM_ID,
    );
    ata
}

// =============================================================================
// DumbMoney AMM Adapter
// =============================================================================

#[derive(Clone)]
pub struct DumbMoneyAmm {
    key: Pubkey,

    // TokenConfig fields
    token_id: u64,
    mint: Pubkey,
    creator: Pubkey,
    fee_wallet: Pubkey,
    reflection_bps: u16,
    burn_bps: u16,
    creator_fee_bps: u16,
    status: u8,
    circulating_supply: u64,
    sol_reserves: u64,
    total_shares: u64,
    first_buy_fee_paid: bool,
    token_config_bump: u8,

    // GlobalConfig fields
    global_config_key: Pubkey,
    platform_fee_bps: u16,
    fee_vault: Pubkey,
    first_buy_fee: u64,
    graduation_mcap: u64,

    // Derived
    sol_vault_key: Pubkey,
}

impl DumbMoneyAmm {
    fn effective_fee_wallet(&self) -> Pubkey {
        if self.fee_wallet == Pubkey::default() {
            self.creator
        } else {
            self.fee_wallet
        }
    }

    fn tokens_remaining(&self) -> u64 {
        BONDING_CURVE_TOKENS.saturating_sub(self.circulating_supply)
    }

    fn quote_buy(&self, sol_amount: u64) -> Result<Quote, AmmError> {
        let remaining = self.tokens_remaining();
        if remaining == 0 {
            return Err(AmmError::Custom(
                "No tokens remaining on bonding curve".into(),
            ));
        }

        let platform_fee = (sol_amount as u128) * (self.platform_fee_bps as u128) / 10000;
        let creator_fee = (sol_amount as u128) * (self.creator_fee_bps as u128) / 10000;
        let reflection_fee = if self.total_shares > 0 {
            (sol_amount as u128) * (self.reflection_bps as u128) / 10000
        } else {
            0
        };

        let total_fee = (platform_fee + creator_fee + reflection_fee) as u64;
        let net_sol_in = sol_amount.saturating_sub(total_fee);

        let tokens_out = calculate_tokens_out(net_sol_in, self.sol_reserves, remaining);
        let tokens_out = tokens_out.min(remaining);

        let fee_pct = if sol_amount > 0 {
            Decimal::from(total_fee) / Decimal::from(sol_amount) * Decimal::from(100)
        } else {
            Decimal::ZERO
        };

        Ok(Quote {
            in_amount: sol_amount,
            out_amount: tokens_out,
            fee_amount: total_fee,
            fee_mint: SOL_MINT,
            fee_pct,
        })
    }

    fn quote_sell(&self, token_amount: u64) -> Result<Quote, AmmError> {
        if self.sol_reserves >= self.graduation_mcap {
            return Err(AmmError::Custom(
                "Token is pending graduation, sells blocked".into(),
            ));
        }

        let remaining = self.tokens_remaining();
        let gross_sol_out = calculate_sol_out(token_amount, self.sol_reserves, remaining);
        let gross_sol_out = gross_sol_out.min(self.sol_reserves);

        let platform_fee = (gross_sol_out as u128) * (self.platform_fee_bps as u128) / 10000;
        let creator_fee = (gross_sol_out as u128) * (self.creator_fee_bps as u128) / 10000;
        let reflection_fee = (gross_sol_out as u128) * (self.reflection_bps as u128) / 10000;

        let total_fee = (platform_fee + creator_fee + reflection_fee) as u64;
        let net_sol_out = gross_sol_out.saturating_sub(total_fee);

        let fee_pct = if gross_sol_out > 0 {
            Decimal::from(total_fee) / Decimal::from(gross_sol_out) * Decimal::from(100)
        } else {
            Decimal::ZERO
        };

        Ok(Quote {
            in_amount: token_amount,
            out_amount: net_sol_out,
            fee_amount: total_fee,
            fee_mint: SOL_MINT,
            fee_pct,
        })
    }

    fn buy_account_metas(&self, user: &Pubkey) -> Vec<AccountMeta> {
        let (holder_account, _) = derive_holder_account(&self.key, user);
        let buyer_ata = derive_ata(user, &self.mint);

        vec![
            AccountMeta::new(*user, true),                               // buyer
            AccountMeta::new_readonly(self.global_config_key, false),     // config
            AccountMeta::new(self.key, false),                           // token_config
            AccountMeta::new(self.sol_vault_key, false),                 // sol_vault
            AccountMeta::new(self.fee_vault, false),                     // fee_vault
            AccountMeta::new(self.effective_fee_wallet(), false),         // creator_wallet
            AccountMeta::new(holder_account, false),                     // holder_account
            AccountMeta::new(self.mint, false),                          // token_mint
            AccountMeta::new(buyer_ata, false),                          // buyer_token_account
            AccountMeta::new_readonly(TOKEN_2022_PROGRAM_ID, false),     // token_program
            AccountMeta::new_readonly(ASSOCIATED_TOKEN_PROGRAM_ID, false), // associated_token_program
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),         // system_program
        ]
    }

    fn sell_account_metas(&self, user: &Pubkey) -> Vec<AccountMeta> {
        let (holder_account, _) = derive_holder_account(&self.key, user);
        let seller_ata = derive_ata(user, &self.mint);

        vec![
            AccountMeta::new(*user, true),                           // seller
            AccountMeta::new_readonly(self.global_config_key, false), // config
            AccountMeta::new(self.key, false),                       // token_config
            AccountMeta::new(holder_account, false),                 // holder_account
            AccountMeta::new(self.sol_vault_key, false),             // sol_vault
            AccountMeta::new(self.fee_vault, false),                 // fee_vault
            AccountMeta::new(self.effective_fee_wallet(), false),     // creator_wallet
            AccountMeta::new(self.mint, false),                      // token_mint
            AccountMeta::new(seller_ata, false),                     // seller_token_account
            AccountMeta::new_readonly(TOKEN_2022_PROGRAM_ID, false), // token_program
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),     // system_program
        ]
    }
}

// =============================================================================
// Jupiter Amm Trait Implementation
// =============================================================================

impl jupiter_amm_interface::Amm for DumbMoneyAmm {
    fn from_keyed_account(
        keyed_account: &KeyedAccount,
        _amm_context: &AmmContext,
    ) -> Result<Self, AmmError>
    where
        Self: Sized,
    {
        let tc = parse_token_config(&keyed_account.account.data())?;

        let (global_config_key, _) = derive_global_config();
        let (sol_vault_key, _) = derive_sol_vault(tc.token_id);

        let fee_wallet = if tc.fee_wallet == Pubkey::default() {
            tc.creator
        } else {
            tc.fee_wallet
        };

        Ok(Self {
            key: keyed_account.key,
            token_id: tc.token_id,
            mint: tc.mint,
            creator: tc.creator,
            fee_wallet,
            reflection_bps: tc.reflection_bps,
            burn_bps: tc.burn_bps,
            creator_fee_bps: tc.creator_fee_bps,
            status: tc.status,
            circulating_supply: tc.circulating_supply,
            sol_reserves: tc.sol_reserves,
            total_shares: tc.total_shares,
            first_buy_fee_paid: tc.first_buy_fee_paid,
            token_config_bump: tc.bump,
            global_config_key,
            platform_fee_bps: 100,
            fee_vault: Pubkey::default(),
            first_buy_fee: 0,
            graduation_mcap: 68_000_000_000,
            sol_vault_key,
        })
    }

    fn label(&self) -> AmmLabel {
        "DumbMoney"
    }

    fn program_id(&self) -> Pubkey {
        PROGRAM_ID
    }

    fn key(&self) -> Pubkey {
        self.key
    }

    fn get_reserve_mints(&self) -> Vec<Pubkey> {
        vec![SOL_MINT, self.mint]
    }

    fn get_accounts_to_update(&self) -> Vec<Pubkey> {
        vec![self.key, self.global_config_key]
    }

    fn update(&mut self, account_provider: impl AccountProvider) -> Result<(), AmmError> {
        // Update TokenConfig
        if let Some(account) = account_provider.get(&self.key) {
            let data = account.data();
            let tc = parse_token_config(data)?;
            self.token_id = tc.token_id;
            self.mint = tc.mint;
            self.creator = tc.creator;
            self.fee_wallet = tc.fee_wallet;
            self.reflection_bps = tc.reflection_bps;
            self.burn_bps = tc.burn_bps;
            self.creator_fee_bps = tc.creator_fee_bps;
            self.status = tc.status;
            self.circulating_supply = tc.circulating_supply;
            self.sol_reserves = tc.sol_reserves;
            self.total_shares = tc.total_shares;
            self.first_buy_fee_paid = tc.first_buy_fee_paid;
            self.token_config_bump = tc.bump;
        }

        // Update GlobalConfig
        if let Some(account) = account_provider.get(&self.global_config_key) {
            let data = account.data();
            let gc = parse_global_config(data)?;
            self.platform_fee_bps = gc.platform_fee_bps;
            self.fee_vault = gc.fee_vault;
            self.first_buy_fee = gc.first_buy_fee;
            self.graduation_mcap = gc.graduation_mcap;
        }

        Ok(())
    }

    fn quote(&self, quote_params: &QuoteParams) -> Result<Quote, AmmError> {
        if quote_params.input_mint == SOL_MINT {
            self.quote_buy(quote_params.amount)
        } else if quote_params.input_mint == self.mint {
            self.quote_sell(quote_params.amount)
        } else {
            Err(AmmError::Custom(format!(
                "Unknown input mint: {}",
                quote_params.input_mint
            )))
        }
    }

    /// Build swap instruction accounts.
    ///
    /// NOTE: Requires Jupiter to add Swap variants:
    ///   - DumbMoneyBuy { sol_amount: u64, min_tokens_out: u64 }
    ///   - DumbMoneySell { token_amount: u64, min_sol_out: u64 }
    ///
    /// Anchor instruction data format:
    ///   Buy:  [sha256("global:buy")[0..8]][sol_amount: u64 LE][min_tokens_out: u64 LE]
    ///   Sell: [sha256("global:sell")[0..8]][token_amount: u64 LE][min_sol_out: u64 LE]
    fn get_swap_and_account_metas(
        &self,
        swap_params: &SwapParams,
    ) -> Result<SwapAndAccountMetas, AmmError> {
        let is_buy = swap_params.source_mint == SOL_MINT;

        let account_metas = if is_buy {
            self.buy_account_metas(&swap_params.token_transfer_authority)
        } else {
            self.sell_account_metas(&swap_params.token_transfer_authority)
        };

        // TODO: Replace with actual Swap variant once Jupiter adds it.
        // For now use TokenSwap as placeholder.
        Ok(SwapAndAccountMetas {
            swap: jupiter_amm_interface::Swap::TokenSwap,
            account_metas,
        })
    }

    fn has_dynamic_accounts(&self) -> bool {
        true
    }

    fn is_active(&self) -> bool {
        self.status == 0 && self.tokens_remaining() > 0
    }

    fn unidirectional(&self) -> bool {
        false
    }

    fn supports_exact_out(&self) -> bool {
        false
    }

    fn program_dependencies(&self) -> Vec<(Pubkey, String)> {
        vec![
            (TOKEN_2022_PROGRAM_ID, "Token-2022".to_string()),
            (ASSOCIATED_TOKEN_PROGRAM_ID, "Associated Token".to_string()),
        ]
    }

    fn get_accounts_len(&self) -> usize {
        12
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use jupiter_amm_interface::Amm;

    #[test]
    fn test_bonding_curve_math_buy() {
        let tokens = calculate_tokens_out(1_000_000_000, 0, BONDING_CURVE_TOKENS);
        assert!(tokens > 0, "Should get tokens for 1 SOL");
        assert!(tokens < BONDING_CURVE_TOKENS, "Should not exceed supply");

        let tokens_10 = calculate_tokens_out(10_000_000_000, 0, BONDING_CURVE_TOKENS);
        assert!(tokens_10 > tokens, "10 SOL > 1 SOL tokens");

        let tokens_high = calculate_tokens_out(
            1_000_000_000,
            10_000_000_000,
            BONDING_CURVE_TOKENS - 200_000_000_000_000_000,
        );
        assert!(tokens_high < tokens, "Higher price = fewer tokens");
    }

    #[test]
    fn test_bonding_curve_math_sell() {
        let sol_reserves = 5_000_000_000;
        let tokens_remaining = BONDING_CURVE_TOKENS - 100_000_000_000_000_000;

        let sol_out = calculate_sol_out(50_000_000_000_000_000, sol_reserves, tokens_remaining);
        assert!(sol_out > 0, "Should get SOL back");
        assert!(sol_out <= sol_reserves, "Should not exceed reserves");
    }

    #[test]
    fn test_bonding_curve_roundtrip() {
        let sol_in: u64 = 1_000_000_000;
        let tokens = calculate_tokens_out(sol_in, 0, BONDING_CURVE_TOKENS);
        let sol_out = calculate_sol_out(tokens, sol_in, BONDING_CURVE_TOKENS - tokens);

        let diff = if sol_out > sol_in {
            sol_out - sol_in
        } else {
            sol_in - sol_out
        };
        assert!(diff < 1000, "Roundtrip diff {} too large", diff);
    }

    #[test]
    fn test_discriminators() {
        let buy_disc = instruction_discriminator("buy");
        let sell_disc = instruction_discriminator("sell");
        assert_ne!(buy_disc, sell_disc);

        let tc_disc = account_discriminator("TokenConfig");
        let gc_disc = account_discriminator("GlobalConfig");
        assert_ne!(tc_disc, gc_disc);
    }

    #[test]
    fn test_pda_derivation() {
        let (config, _) = derive_global_config();
        assert_ne!(config, Pubkey::default());

        let (vault, _) = derive_sol_vault(1);
        assert_ne!(vault, Pubkey::default());

        let user = Pubkey::new_unique();
        let tc = Pubkey::new_unique();
        let (holder, _) = derive_holder_account(&tc, &user);
        assert_ne!(holder, Pubkey::default());
    }

    #[test]
    fn test_is_active() {
        let mut amm = DumbMoneyAmm {
            key: Pubkey::default(),
            token_id: 1,
            mint: Pubkey::default(),
            creator: Pubkey::default(),
            fee_wallet: Pubkey::default(),
            reflection_bps: 1000,
            burn_bps: 100,
            creator_fee_bps: 100,
            status: 0,
            circulating_supply: 0,
            sol_reserves: 0,
            total_shares: 0,
            first_buy_fee_paid: false,
            token_config_bump: 255,
            global_config_key: Pubkey::default(),
            platform_fee_bps: 100,
            fee_vault: Pubkey::default(),
            first_buy_fee: 0,
            graduation_mcap: 68_000_000_000,
            sol_vault_key: Pubkey::default(),
        };

        assert!(amm.is_active());

        amm.status = 1;
        assert!(!amm.is_active());

        amm.status = 0;
        amm.circulating_supply = BONDING_CURVE_TOKENS;
        assert!(!amm.is_active());
    }

    #[test]
    fn test_fee_calculation() {
        let amm = DumbMoneyAmm {
            key: Pubkey::default(),
            token_id: 1,
            mint: Pubkey::default(),
            creator: Pubkey::default(),
            fee_wallet: Pubkey::default(),
            reflection_bps: 1000,
            burn_bps: 100,
            creator_fee_bps: 100,
            status: 0,
            circulating_supply: 100_000_000_000_000_000,
            sol_reserves: 5_000_000_000,
            total_shares: 100_000_000_000_000_000,
            first_buy_fee_paid: true,
            token_config_bump: 255,
            global_config_key: Pubkey::default(),
            platform_fee_bps: 100,
            fee_vault: Pubkey::default(),
            first_buy_fee: 0,
            graduation_mcap: 68_000_000_000,
            sol_vault_key: Pubkey::default(),
        };

        let quote = amm.quote_buy(1_000_000_000).unwrap();
        assert_eq!(quote.in_amount, 1_000_000_000);
        assert_eq!(quote.fee_amount, 120_000_000); // 12% of 1 SOL
        assert!(quote.out_amount > 0);
    }
}
