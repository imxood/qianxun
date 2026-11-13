//! 同步域：本地 git 推拉（commands.rs）+ 远程同步客户端（remote.rs，R4）。
//!
//! - `commands`：笔记库 git init / pull / push（系统 git，ADR-013）。
//! - `remote`：与服务端 `/api/sync/*` 对接的 PC 同步客户端
//!   （vault 笔记 + dsh-home AGENTS.md / skills/**，30s 周期 + 手动触发）。

pub mod commands;
pub mod remote;
