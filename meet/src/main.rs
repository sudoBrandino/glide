use glide_meet::{config, config::Config, server};
use std::process::ExitCode;

const HELP: &str = "Glide's meeting point

  glide-meet init https://meet.example.org [--behind-proxy]   print a new config file
  glide-meet link [--config FILE]                            print the links for Glide's settings
  glide-meet run [--config FILE]                             run the server

FILE is /etc/glide-meet/config.toml if not given.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("glide-meet: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[&str]) -> Result<(), String> {
    match args {
        ["init", rest @ ..] => {
            let proxy = rest.contains(&"--behind-proxy");
            let [url] = rest.iter().filter(|a| **a != "--behind-proxy").collect::<Vec<_>>()[..] else { return Err(HELP.into()) };
            let text = config::template(url.trim_end_matches('/'), proxy);
            Config::parse(&text)?;
            print!("{text}");
            Ok(())
        }
        ["link", rest @ ..] => {
            load(rest)?.links().for_each(|l| println!("{l}"));
            Ok(())
        }
        ["run", rest @ ..] => serve(load(rest)?),
        ["--version"] => {
            println!("glide-meet {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["--help" | "-h" | "help"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}

fn load(args: &[&str]) -> Result<Config, String> {
    let path = match args {
        [] => "/etc/glide-meet/config.toml",
        ["--config", p] => p,
        _ => return Err(HELP.into()),
    };
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Config::parse(&text).map_err(|e| format!("{path}: {e}"))
}

#[tokio::main]
async fn serve(config: Config) -> Result<(), String> {
    let server = server::start(config).await?;
    for a in &server.addresses {
        println!("listening on {a}");
    }
    for a in &server.stun {
        println!("answering STUN on {a} (UDP)");
    }
    stop_signal().await;
    println!("stopping");
    Ok(())
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
