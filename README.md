# DumbMoney Jupiter AMM Adapter

Jupiter AMM adapter for [DumbMoney](https://dumbmoney.fun) bonding curve tokens. Enables Jupiter-powered trading bots (Trojan, BonkBot, Photon, etc.) to route through DumbMoney bonding curves before Raydium graduation.

## Overview

DumbMoney is a Solana token launchpad where tokens trade on a constant-product bonding curve (SOL <-> Token). This adapter implements Jupiter's `Amm` trait so Jupiter's routing engine can include these curves as a liquidity source.

| | |
|---|---|
| **Program ID** | `2igBCBf2ne3CSnnaM9GdJimkpvuKof8NNBfL5DHkoVPr` |
| **Token Standard** | Token-2022 |
| **Curve** | Constant product (x * y = k) with virtual reserves |
| **Pool Account** | `TokenConfig` PDA (one per token) |
| **Instructions** | Separate `buy` and `sell` (directional) |

## Building

```bash
cargo build
```

## Testing

```bash
cargo test
```

7 tests covering bonding curve math, fee calculations, PDA derivation, roundtrip accuracy, and is_active gating.

## Integration Details

See [INTEGRATION_REQUEST.md](INTEGRATION_REQUEST.md) for the full technical spec including account layouts, PDA seeds, fee structure, and instruction formats.

## How It Works

1. Jupiter's indexer discovers `TokenConfig` accounts owned by the program
2. Adapter deserializes on-chain state and computes accurate quotes
3. Jupiter routes swaps through the bonding curve via CPI
4. When a token graduates (reaches 68 SOL reserves), adapter reports `is_active = false` and Jupiter routes via Raydium natively

## License

MIT
