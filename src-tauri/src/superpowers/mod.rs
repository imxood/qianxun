//! 内置 Superpowers 技能（qx-superpowers）。
//!
//! 技能树 vendored 进安装包（见 `assets/PROVENANCE.md`），由宿主托管插件形态
//! 部署到 profile：bootstrap 每会话注入，技能目录由第二个 skill-filesystem
//! 实例暴露。零第三方依赖。

pub mod commands;
