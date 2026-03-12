# DumbMoney — Jupiter AMM Integration Request

## Protocol Overview

**DumbMoney** is a Solana token launchpad with a bonding curve AMM. Users create tokens that trade on a constant-product bonding curve (SOL ↔ Token) until the curve reaches a graduation threshold, at which point liquidity migrates to Raydium automatically.

Tokens on the bonding curve currently have **no external DEX liquidity**, meaning Jupiter-powered bots and aggregators can't route through them. This integration fixes that — enabling all Jupiter-powered tools (Trojan, BonkBot, Photon, Birdeye, etc.) to trade bonding curve tokens.

This is the same pattern pump.fun followed to enable bot trading on their bonding curves.

## Technical Details

| Field | Value |
|-------|-------|
| **Program ID** | `2igBCBf2ne3CSnnaM9GdJimkpvuKof8NNBfL5DHkoVPr` |
| **Token Standard** | Token-2022 (with transfer fees) |
| **Pool Account** | `TokenConfig` PDA (one per token, owned by program) |
| **Reserve Mints** | Native SOL (WSOL) ↔ Token-2022 mint |
| **Curve Type** | Constant product (x * y = k) with virtual reserves |
| **Virtual SOL Reserves** | 30 SOL |
| **Virtual Token Reserves** | 1.073B tokens (9 decimals) |
| **Tokens on Curve** | 800M (80% of 1B supply) |
| **Graduation Threshold** | 68 SOL real reserves |
| **Instructions** | Separate `buy` and `sell` (directional, like pump.fun) |
| **Dynamic Accounts** | Yes — `HolderAccount` PDA + buyer ATA depend on user |

## Fee Structure

Fees are deducted from SOL (input on buy, output on sell):

| Fee | BPS | Note |
|-----|-----|------|
| Platform fee | 100 (1%) | Goes to protocol fee vault |
| Creator fee | Configurable per token | Goes to token creator |
| Reflection fee | Configurable per token | Distributed to holders (only if holders exist) |

## Instructions

### Buy — `sha256("global:buy")[0..8]`
**Args:** `sol_amount: u64, min_tokens_out: u64`

12 accounts:
1. `buyer` (signer, writable)
2. `config` — GlobalConfig PDA `[b"config"]`
3. `token_config` — TokenConfig PDA (writable)
4. `sol_vault` — PDA `[b"sol_vault", token_id.to_le_bytes()]` (writable)
5. `fee_vault` — from GlobalConfig (writable)
6. `creator_wallet` — from TokenConfig (writable)
7. `holder_account` — PDA `[b"holder", token_config, buyer]` (writable, init_if_needed)
8. `token_mint` — Token-2022 mint (writable)
9. `buyer_token_account` — Token-2022 ATA (writable, init_if_needed)
10. `token_program` — Token-2022: `TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb`
11. `associated_token_program` — `ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL`
12. `system_program` — `11111111111111111111111111111111`

### Sell — `sha256("global:sell")[0..8]`
**Args:** `token_amount: u64, min_sol_out: u64`

11 accounts:
1. `seller` (signer, writable)
2. `config` — GlobalConfig PDA
3. `token_config` — TokenConfig PDA (writable)
4. `holder_account` — PDA `[b"holder", token_config, seller]` (writable)
5. `sol_vault` — (writable)
6. `fee_vault` — (writable)
7. `creator_wallet` — (writable)
8. `token_mint` — (writable)
9. `seller_token_account` — Token-2022 ATA (writable)
10. `token_program` — Token-2022
11. `system_program`

## Swap Variants Needed

Jupiter will need two new `Swap` enum variants (same pattern as pump.fun):

```rust
DumbMoneyBuy { sol_amount: u64, min_tokens_out: u64 }
DumbMoneySell { token_amount: u64, min_sol_out: u64 }
```

## SDK / Adapter

The complete Jupiter AMM adapter implementing the `Amm` trait is ready:

- **Crate:** `dumbmoney-jupiter-amm`
- **Repo:** https://github.com/errick0x/dumbmoney (private — can grant access or publish adapter separately)
- **Path:** `jupiter-adapter/`
- **Compiles and passes all tests** (bonding curve math, fee calculation, PDA derivation, roundtrip accuracy, is_active gating)

### What the adapter does:
- Deserializes `TokenConfig` and `GlobalConfig` accounts (manual byte parsing, no borsh dependency conflicts)
- Computes bonding curve quotes matching on-chain math exactly (u128 precision)
- Derives all PDAs: global_config, sol_vault, holder_account, Token-2022 ATA
- Reports `has_dynamic_accounts = true` (holder PDA depends on swapper)
- `is_active = false` when token has graduated (status != 0) or curve is empty
- `supports_exact_out = false` (input-only quoting)
- No network calls during quoting

### Account Discovery
Jupiter's indexer can discover all active pools by fetching all accounts owned by `2igBCBf2ne3CSnnaM9GdJimkpvuKof8NNBfL5DHkoVPr` with the `TokenConfig` discriminator (`sha256("account:TokenConfig")[0..8]`). Filter to `status == 0` for active bonding curves.

## Anti-Snipe Protection

First 5 minutes after token creation: max 0.5 SOL buy, 30-second cooldown between buys per wallet. Jupiter quotes will still be accurate — the on-chain program enforces these limits and will reject transactions that exceed them.

## Lifecycle

1. Token created → bonding curve active → Jupiter routes through adapter
2. Curve reaches 68 SOL → graduation triggered → liquidity migrates to Raydium
3. Adapter reports `is_active = false` → Jupiter routes via Raydium natively

No overlap — clean handoff.

## Links

- **Program (Solana Explorer):** https://explorer.solana.com/address/2igBCBf2ne3CSnnaM9GdJimkpvuKof8NNBfL5DHkoVPr
- **App:** https://dumbmoney.fun
- **GitHub:** https://github.com/errick0x/dumbmoney (private)
- **Twitter:** https://x.com/dumbmoneyfun

## Contact

Available to grant repo access, answer technical questions, and iterate on the adapter as needed. Happy to fork the SDK if that's the preferred workflow.
