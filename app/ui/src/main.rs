//! FootageFix's interface: the shared job shell with FootageFix's configuration.
//! Built by Trunk into WebAssembly (see Cargo.toml and Trunk.toml).

fn main() {
    job_shell::mount(job_shell::AppConfig::footagefix());
}
