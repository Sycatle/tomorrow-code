//! CLI, headless, daemon, ACP, channels, remote and teleport, HTTP API and light web, bench,
//! update (ADR 0002, 0011, 0013).

use std::io::{self, Write};
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("login") {
        println!("tmrw {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let result = match args.next().as_deref() {
        // Explicit opt-in to per-token API billing; the key is read from stdin.
        Some("--api-key") => tmrw_provider::login_api_key(|| {
            eprint!("Anthropic API key: ");
            io::stderr().flush()?;
            let mut key = String::new();
            io::stdin().read_line(&mut key)?;
            Ok(key)
        }),
        _ => {
            tmrw_provider::login(|url| {
                println!("Open this URL in your browser and authorize access:\n\n{url}\n");
                print!("Paste the code shown by the browser: ");
                io::stdout().flush()?;
                let mut code = String::new();
                io::stdin().read_line(&mut code)?;
                Ok(code)
            })
            .await
        }
    };
    match result {
        Ok(()) => {
            println!("Logged in.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Login failed: {}", error.message);
            ExitCode::FAILURE
        }
    }
}
