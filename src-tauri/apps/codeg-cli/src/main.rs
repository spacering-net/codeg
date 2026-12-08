//! `codeg-cli`: run a prompt through a running codeg from a script or CI.
//! Everything is in the `codeg_cli` library; see `docs/cli.md`.

fn main() -> std::process::ExitCode {
    codeg_cli::main()
}
