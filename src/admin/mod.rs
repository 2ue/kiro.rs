//! Admin API 模块
//!
//! 提供凭据管理和监控功能的 HTTP API
//!
//! # 功能
//! - 查询所有凭据状态
//! - 启用/禁用凭据
//! - 修改凭据优先级
//! - 重置失败计数
//! - 查询凭据账号信息
//!
//! # 使用
//! ```ignore
//! let admin_service = AdminService::new(AdminServiceDependencies { /* ... */ });
//! let admin_state = AdminState::new(admin_api_key, admin_service);
//! let admin_router = create_admin_router(admin_state);
//! ```

mod capture_handlers;
mod error;
mod handlers;
mod inventory;
mod inventory_push_queue;
mod middleware;
mod public_pool;
mod route_scenarios;
mod router;
mod score_profile;
mod screening_handlers;
mod service;
mod slots;
pub mod types;

pub use inventory::spawn_inventory_renewal_worker;
pub use middleware::{AdminApiKeyStore, AdminState};
pub use public_pool::create_public_pool_router;
pub use router::create_admin_router;
pub use service::{AdminService, AdminServiceDependencies};
