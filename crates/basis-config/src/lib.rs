//! C#-compatible configuration loading.

pub mod config;

pub use config::{
    apply_env, apply_file, description, ensure_default_file, ensure_schema, load_transport,
    replace_file, update_values, RestrictionMode, ServerConfig,
};
