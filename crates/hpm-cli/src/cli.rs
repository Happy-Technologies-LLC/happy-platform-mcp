//! Top-level argument dispatch (port of `src/cli.js`).

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use hpm_core::config::Env;
use hpm_core::keychain::{LazySecretStore, SecretStore};

use crate::instance_cli::{
    BIND_USAGE_LINE, CliContext, SECRET_ARGUMENT_ERROR, USAGE, contains_secret_argument,
    run_instance_cli,
};

/// What `dispatch` decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Dispatch {
    /// Run the stdio MCP server; `docs_only` is the `--docs-only` flag.
    Serve { docs_only: bool },
    /// `instance …` subcommand.
    Instance,
    /// Finished with this exit code.
    Exit(i32),
}

/// Pre-instance dispatch: secrets check, serve, help, unknown.
pub fn route(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> Dispatch {
    if contains_secret_argument(args) {
        let _ = writeln!(stderr, "{SECRET_ARGUMENT_ERROR}");
        return Dispatch::Exit(2);
    }
    // `--docs-only` is accepted only as the sole argument, as in 6.2.0, but (unlike
    // 6.2.0, where it was a no-op, #105) it forces docs-only mode; without it the
    // mode is decided from env and config (`crate::stdio_mode`).
    if args.is_empty() {
        return Dispatch::Serve { docs_only: false };
    }
    if args.len() == 1 && args[0] == "--docs-only" {
        return Dispatch::Serve { docs_only: true };
    }
    if args[0] == "instance" {
        return Dispatch::Instance;
    }
    if matches!(args[0].as_str(), "--help" | "-h" | "help") {
        let _ = writeln!(stdout, "{USAGE}\n{BIND_USAGE_LINE}");
        return Dispatch::Exit(0);
    }
    // 7.0 addition: release smoke tests (npm, image, Homebrew) call `--version`.
    if matches!(args[0].as_str(), "--version" | "-V") {
        let _ = writeln!(stdout, "{}", env!("CARGO_PKG_VERSION"));
        return Dispatch::Exit(0);
    }
    let _ = writeln!(stderr, "Unknown command. Use --help for usage.");
    Dispatch::Exit(2)
}

/// `dispatch(argv, dependencies)` with injected context for `instance`.
pub async fn dispatch_instance(args: &[String], ctx: &mut CliContext<'_>) -> i32 {
    run_instance_cli(args, ctx).await
}

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// Process entry: routes, then serves or runs the instance CLI.
pub fn main(args: &[String]) -> ExitCode {
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    match route(args, &mut stdout, &mut stderr) {
        Dispatch::Serve { docs_only } => {
            if let Err(e) = crate::tls_env::apply_process_env() {
                let _ = writeln!(stderr, "{}: {e}", crate::NAME);
                return ExitCode::FAILURE;
            }
            // A-6: like 6.2.0, only the servers read `.env`, not `instance …`/help.
            crate::http::load_dotenv();
            crate::serve_stdio(docs_only)
        }
        Dispatch::Exit(code) => exit(code),
        Dispatch::Instance => {
            if let Err(e) = crate::tls_env::apply_process_env() {
                let _ = writeln!(stderr, "{}: {e}", crate::NAME);
                return ExitCode::FAILURE;
            }
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = writeln!(stderr, "{e}");
                    return ExitCode::FAILURE;
                }
            };
            // Opened on first credential operation, never for help/list/usage errors.
            let secrets: Arc<dyn SecretStore> = Arc::new(LazySecretStore::os());
            let env = Env::process();
            let mut ctx = CliContext::from_env(&env, secrets, &mut stdout, &mut stderr);
            exit(runtime.block_on(dispatch_instance(args, &mut ctx)))
        }
    }
}
