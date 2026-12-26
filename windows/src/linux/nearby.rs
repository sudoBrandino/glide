//! `glide connect` without an address: the computers nearby that wait to be paired, to choose from.

use crate::nearby::{look, Found, List};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// How long to look for the first computer, and then for others.
const FIRST: Duration = Duration::from_secs(8);
const OTHERS: Duration = Duration::from_millis(1500);

const NONE: &str = "No computer nearby waits to be paired. Start pairing on the other one
(Settings → This Computer → Pair New Viewer… on a Mac, This computer → Pair a computer on Windows,
glide host pair on Linux) and try again, or give its address:
glide connect ADDRESS";

/// One line for each, with the number to type.
fn table(l: &List) -> String {
    let wide = l.0.iter().map(|f| f.name.chars().count()).max().unwrap_or(0);
    let line = |(i, f): (usize, &Found)| format!("{:>4}  {:wide$}  {:7}  {}\n", i + 1, f.name, f.system().unwrap_or(""), f.address());
    l.0.iter().enumerate().map(line).collect()
}

/// The chosen one's address, or how the command ends.
pub fn choose() -> Result<String, ExitCode> {
    let (tx, rx) = channel();
    let looking = look(move |l| drop(tx.send(l))).map_err(|e| {
        eprintln!("This computer can't look for others ({e}). Give an address: glide connect ADDRESS");
        ExitCode::from(1)
    })?;
    eprintln!("Looking for computers nearby that wait to be paired…");
    let (mut list, mut until) = (List::default(), Instant::now() + FIRST);
    while let Ok(l) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        if list.0.is_empty() && !l.0.is_empty() {
            until = Instant::now() + OTHERS;
        }
        list = l;
    }
    drop(looking);
    if list.0.is_empty() {
        eprintln!("{NONE}");
        return Err(ExitCode::from(1));
    }
    print!("{}", table(&list));
    if !std::io::stdin().is_terminal() {
        return Err(ExitCode::SUCCESS);
    }
    loop {
        print!("Connect to which one? Its number, or Enter for none: ");
        let _ = std::io::stdout().flush();
        let mut s = String::new();
        if std::io::stdin().read_line(&mut s).is_err() || s.trim().is_empty() {
            return Err(ExitCode::SUCCESS);
        }
        if let Some(f) = s.trim().parse::<usize>().ok().and_then(|n| list.0.get(n.checked_sub(1)?)) {
            return Ok(f.address());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_aligned() {
        let mut l = List::default();
        l.add("Büro", "buero.local", None, 7421);
        l.add("Studio Mac", "studio.local", None, 7420);
        l.add("Odd", "odd.local", None, 9000);
        assert_eq!(table(&l), "   1  Büro        Windows  buero.local:7421\n   2  Studio Mac  Mac      studio.local:7420\n   3  Odd                  odd.local:9000\n");
    }
}
