// Compile just the desktop loader and its platform types for the build host,
// so cross-builds validate the embedded bytes without running target binaries.
#[allow(dead_code)]
#[path = "src/agent_catalog.rs"]
mod agent_catalog;
#[allow(dead_code)]
#[path = "src/platform.rs"]
mod platform;

fn main() {
    println!("cargo:rerun-if-changed=resources/agent-catalog.json");
    agent_catalog::builtin_agent_catalog();
}
