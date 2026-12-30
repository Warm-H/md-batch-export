//! Typora 控制子系统：配置安全注入/还原、进程与端口探测、CDP 导出引擎。
pub mod conf;
pub mod engine;
pub mod process;

pub use conf::{
    cleanup_legacy_injection, conf_debug_port, ensure_debug_flag, restore_debug_flag,
    DebugPortGuard,
};
pub use engine::{check_artifact, Engine, EngineError};
pub use process::{prepare_port, probe_env, typora_running, EnvStatus};
