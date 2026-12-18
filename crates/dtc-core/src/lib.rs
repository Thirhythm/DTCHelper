//! DTCHelper 领域层。
//!
//! 该 crate 不依赖任何 UI 框架，可单独编译为命令行程序用于验证
//! 检测、下载、安装与流程引擎行为。

pub mod addons;
pub mod detection;
pub mod extensions;
pub mod flow;
pub mod health;
pub mod install;
pub mod logging;
pub mod mirror_stats;
pub mod models;
pub mod package_manager;
pub mod registry;
pub mod settings;
pub mod shortcut;
pub mod tasks;
pub mod uninstall;
pub mod version;
pub mod version_cache;
pub mod win;
pub mod yaml;
