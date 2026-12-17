use avm_scenario_check::{Report, Verdict, check};
use serde::de::DeserializeOwned;
use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

const INPUT_LIMIT: u64 = 8 * 1024 * 1024;
const USAGE: &str = "Usage: avm-scenario-check SCENARIO.json EVIDENCE.json [--summary report.md]";

fn input<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    if !fs::metadata(path)
        .map_err(|e| e.kind().to_string())?
        .is_file()
    {
        return Err("not a regular file".into());
    }
    let file = fs::File::open(path).map_err(|e| e.kind().to_string())?;
    if !file.metadata().map_err(|e| e.kind().to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(INPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.kind().to_string())?;
    if bytes.len() as u64 > INPUT_LIMIT {
        return Err("input exceeds 8 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "invalid JSON or schema at line {}, column {}",
            e.line(),
            e.column()
        )
    })
}

fn label(v: Verdict) -> &'static str {
    match v {
        Verdict::Pass => "PASS",
        Verdict::Fail => "FAIL",
        Verdict::Inconclusive => "INCONCLUSIVE",
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let (scenario, evidence, summary) = match args.as_slice() {
        [s, e] => (s, e, None),
        [s, e, flag, m] if flag == "--summary" => (s, e, Some(m)),
        _ => return Err(USAGE.into()),
    };
    let report = match (input(Path::new(scenario)), input(Path::new(evidence))) {
        (Ok(s), Ok(e)) => check(&s, &e),
        (s, e) => {
            let mut r = Report::default();
            if let Err(err) = s {
                r.add(Verdict::Inconclusive, "scenario_input", err);
            }
            if let Err(err) = e {
                r.add(Verdict::Inconclusive, "evidence_input", err);
            }
            r.finish()
        }
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report)?;
    writeln!(stdout)?;
    if let Some(path) = summary {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        writeln!(f, "### AVM Scenario Check: {}\n", label(report.verdict))?;
        for c in &report.checks {
            writeln!(
                f,
                "- `{}` · **{}**: {}",
                c.check,
                label(c.verdict),
                c.detail
            )?;
        }
        writeln!(f, "\n{}", report.scope)?;
    }
    Ok(ExitCode::from(match report.verdict {
        Verdict::Pass => 0,
        Verdict::Fail => 1,
        Verdict::Inconclusive => 2,
    }))
}
fn main() -> ExitCode {
    run().unwrap_or_else(|e| {
        eprintln!("{e}");
        ExitCode::from(2)
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn fifo_input_is_rejected_without_opening_it() {
        let path = env::temp_dir().join(format!("avm-scenario-fifo-{}", std::process::id()));
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let result = input::<serde_json::Value>(&path);
        fs::remove_file(path).unwrap();
        assert_eq!(result.unwrap_err(), "not a regular file");
    }
}
