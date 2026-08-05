#[cfg(feature = "desktop")]
mod app;
pub mod credentials;
pub mod domain;
pub mod error;
pub mod oauth;
pub mod providers;
pub mod service;
pub mod store;
pub mod sync;
pub mod worker;

pub use error::{AppError, AppResult};

#[cfg(feature = "desktop")]
pub fn run() {
    app::run();
}
