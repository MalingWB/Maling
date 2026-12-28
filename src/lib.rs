#[cfg(test)]
extern crate self as gold_band;
#[cfg(test)]
#[path = "../tests/fixtures/git_environment.rs"]
mod git_environment;

pub mod acp;
pub mod agent_catalog;
pub mod app;
pub mod artifacts;
pub mod channel;
pub mod cli;
pub mod config;
pub mod control;
pub mod domain;
pub mod dsl;
pub mod dynamic;
pub mod dynamic_store;
pub mod execution_plan;
pub mod external_apps;
pub mod forge;
pub mod frontmatter;
pub mod git;
pub mod im;
pub mod mcp;
pub mod memory;
pub mod multica_delivery;
pub mod npx_cache;
pub mod observability;
pub mod onboarding;
pub mod personal_analytics;
pub mod platform;
pub mod process;
pub mod prompts;
pub mod provider;
pub mod remote_image_trust;
pub mod runtime;
pub mod runtime_error;
pub mod scheduler;
pub mod skill;
pub mod storage;
pub mod theme;
pub mod workflow_dependency;
pub mod workflow_model_binding;
