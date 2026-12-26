use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::process;

use scm_lp_optimizer::run::{LogLevel, RunControl, RunLog};
use scm_lp_optimizer::{available_solvers, run_optimization_with, VERSION};
use scm_lp_optimizer::schema::OptimizeRequestPayload;

fn print_usage(prog: &str) {
    eprintln!("Usage: {} [--input <input.json>] [--output <output.json>] [--objective cost|profit]", prog);
    eprintln!("  --objective overrides config.profit_maximization (cost: minimize cost, profit: maximize profit).");
    eprintln!("  --version prints the version and the solvers of this build.");
    eprintln!("  If --input is omitted or '-', reads JSON from stdin.");
    eprintln!("  If --output is omitted or '-', writes JSON to stdout.");
    eprintln!("  SCM_LP_LOG=error|warn|info|debug logs each run to stderr, or to the file in SCM_LP_LOG_FILE.");
}

/// The command line is wrong: show how to use it.
fn usage_error(prog: &str) -> ! {
    print_usage(prog);
    process::exit(1)
}

fn fail(message: String) -> ! {
    eprintln!("{message}");
    process::exit(1)
}

#[derive(Default)]
struct Args {
    input: Option<String>,
    output: Option<String>,
    /// `--objective`: maximize profit (or not).
    profit: Option<bool>,
}

/// Exits after `--help`, `--version` and wrong arguments.
fn parse_args() -> Args {
    let args: Vec<String> = env::args().collect();
    let prog = &args[0];
    let mut out = Args::default();
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-i" | "--input" => out.input = Some(rest.next().unwrap_or_else(|| usage_error(prog)).clone()),
            "-o" | "--output" => out.output = Some(rest.next().unwrap_or_else(|| usage_error(prog)).clone()),
            "--objective" => {
                out.profit = match rest.next().map(String::as_str) {
                    Some("cost") => Some(false),
                    Some("profit") => Some(true),
                    _ => usage_error(prog),
                }
            }
            "-V" | "--version" => {
                println!("scm-lp-cli {VERSION} (solvers: {})", available_solvers().join(", "));
                process::exit(0);
            }
            "-h" | "--help" => {
                print_usage(prog);
                process::exit(0);
            }
            other if out.input.is_none() && !other.starts_with('-') => out.input = Some(other.to_string()),
            _ => usage_error(prog),
        }
    }
    out
}

fn read_input(path: Option<&str>) -> String {
    match path {
        None | Some("-") => {
            let mut buf = String::new();
            if let Err(e) = io::stdin().read_to_string(&mut buf) {
                fail(format!("Error reading stdin: {e}"));
            }
            buf
        }
        Some(path) => {
            fs::read_to_string(path).unwrap_or_else(|e| fail(format!("Error reading input file '{path}': {e}")))
        }
    }
}

fn write_output(path: Option<&str>, json: &str) {
    match path {
        None | Some("-") => {
            let _ = io::stdout().write_all(json.as_bytes());
            let _ = io::stdout().write_all(b"\n");
        }
        Some(path) => {
            if let Err(e) = fs::write(path, json) {
                fail(format!("Error writing output file '{path}': {e}"));
            }
        }
    }
}

fn error_json(message: String) -> String {
    let body = serde_json::json!({
        "status": "error",
        "objective_value": null,
        "bottlenecks": [],
        "warnings": [],
        "error_msg": message,
        "facts": [],
        "edits": []
    });
    serde_json::to_string_pretty(&body).unwrap()
}

fn main() {
    let args = parse_args();
    let raw_json = read_input(args.input.as_deref());
    let mut req: OptimizeRequestPayload =
        serde_json::from_str(&raw_json).unwrap_or_else(|e| fail(format!("Error parsing JSON input: {e}")));
    if let Some(profit) = args.profit {
        req.config.profit_maximization = profit;
    }

    // Off unless asked for: programs that call this one may read its stderr.
    let log = RunLog::from_env("cli", LogLevel::Off);
    let control = RunControl::default();
    log.started(&control, &req);
    let result = run_optimization_with(&req, &control);
    log.finished(&control, &req, &result);
    let resp = result.unwrap_or_else(|e| {
        eprintln!("{}", error_json(e.to_string()));
        process::exit(2)
    });

    let out_json =
        serde_json::to_string_pretty(&resp).unwrap_or_else(|e| fail(format!("Error serializing JSON output: {e}")));
    write_output(args.output.as_deref(), &out_json);
}
