//! One optimization run: cancelling it from another thread, what it measured, and its log line.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::schema::{OptimizeRequestPayload, OptimizeResponsePayload, OptimizerError, RunStats};
use crate::solver_clarabel::SolveResult;

/// Where a run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Formulating,
    Solving,
    PostProcessing,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Formulating => "formulating",
            Phase::Solving => "solving",
            Phase::PostProcessing => "postprocessing",
        }
    }
}

/// Handle on a run, shared between the thread that computes and those that watch or cancel it.
#[derive(Debug)]
pub struct RunControl {
    id: String,
    cancelled: AtomicBool,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    phase: Phase,
    since: Instant,
    /// Time spent per phase, in the order of [`Phase`].
    spent: [Duration; 3],
    stats: RunStats,
}

impl Default for RunControl {
    fn default() -> Self {
        Self::new(new_run_id())
    }
}

impl RunControl {
    pub fn new(id: String) -> Self {
        let state =
            State { phase: Phase::Formulating, since: Instant::now(), spent: Default::default(), stats: RunStats::default() };
        Self { id, cancelled: AtomicBool::new(false), state: Mutex::new(state) }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Ask the run to stop. HiGHS stops at its next check; Clarabel finishes the current solve first.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub(crate) fn check(&self) -> Result<(), OptimizerError> {
        if self.is_cancelled() { Err(OptimizerError::Cancelled) } else { Ok(()) }
    }

    pub(crate) fn cancel_flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn phase(&self) -> Phase {
        self.state().phase
    }

    /// Start the clock: the time since `self` was created does not belong to the run.
    pub(crate) fn start(&self) -> Result<(), OptimizerError> {
        self.check()?;
        self.state().since = Instant::now();
        Ok(())
    }

    pub(crate) fn enter(&self, phase: Phase) -> Result<(), OptimizerError> {
        self.check()?;
        let mut s = self.state();
        let now = Instant::now();
        let spent = now - s.since;
        let last = s.phase as usize;
        s.spent[last] += spent;
        (s.phase, s.since) = (phase, now);
        Ok(())
    }

    pub(crate) fn set_size(&self, solver: &str, variables: usize, integers: usize, constraints: usize) {
        let mut s = self.state();
        s.stats.solver = solver.to_string();
        (s.stats.variables, s.stats.integer_variables, s.stats.constraints) = (variables, integers, constraints);
    }

    /// Several solves of one run: the last status and gap count, the time limit if any of them hit it.
    pub(crate) fn solved(&self, r: &SolveResult) {
        let mut s = self.state();
        s.stats.solves += 1;
        s.stats.solver_status = r.status.clone();
        s.stats.time_limit_reached |= r.time_limit_reached;
        s.stats.mip_gap = r.mip_gap;
    }

    /// The run's numbers so far, with the time of the current phase up to now.
    pub fn stats(&self) -> RunStats {
        let s = self.state();
        let mut spent = s.spent;
        spent[s.phase as usize] += s.since.elapsed();
        let ms = |d: Duration| (d.as_secs_f64() * 1e4).round() / 10.0;
        RunStats {
            run_id: self.id.clone(),
            formulation_ms: ms(spent[0]),
            solve_ms: ms(spent[1]),
            postprocess_ms: ms(spent[2]),
            peak_memory_mb: peak_memory_mb(),
            ..s.stats.clone()
        }
    }
}

/// Random 128-bit id: whoever knows it may cancel the run.
pub fn new_run_id() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    // Every `RandomState` has its own random keys.
    let part = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", part(), part())
}

/// Most memory this process has used so far (all runs of a server together).
#[cfg(windows)]
fn peak_memory_mb() -> Option<f64> {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        others: [usize; 7],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(process: *mut std::ffi::c_void, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
    }
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    let mut counters = ProcessMemoryCounters { cb, ..Default::default() };
    // SAFETY: the struct has the layout of PROCESS_MEMORY_COUNTERS and `cb` is its size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, cb) } != 0;
    ok.then(|| to_mb(counters.peak_working_set_size as f64))
}

#[cfg(target_os = "linux")]
fn peak_memory_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: f64 = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?.split_whitespace().next()?.parse().ok()?;
    Some(to_mb(kb * 1024.0))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn peak_memory_mb() -> Option<f64> {
    None
}

#[cfg(any(windows, target_os = "linux"))]
fn to_mb(bytes: f64) -> f64 {
    (bytes / 1024.0 / 1024.0 * 10.0).round() / 10.0
}

/// Detail of the log, from `SCM_LP_LOG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Off,
    /// Failed runs.
    Error,
    /// Also runs cut off by the time limit or cancelled.
    Warn,
    /// Every run.
    Info,
    /// Also the start of a run, the warnings by code and error messages (which can name items and
    /// quantities).
    Debug,
}

impl LogLevel {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "error" => Self::Error,
            "warn" => Self::Warn,
            "info" => Self::Info,
            "debug" => Self::Debug,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

/// Writes one JSON object per line to stderr, or to the file in `SCM_LP_LOG_FILE`.
#[derive(Debug, Clone)]
pub struct RunLog {
    pub level: LogLevel,
    pub file: Option<String>,
    /// Program that runs the optimization.
    pub source: &'static str,
}

impl RunLog {
    pub fn from_env(source: &'static str, default: LogLevel) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let level = var("SCM_LP_LOG").map_or(default, |v| {
            LogLevel::parse(&v).unwrap_or_else(|| {
                eprintln!("SCM_LP_LOG: unknown level '{v}' (off, error, warn, info, debug); using {}", default.name());
                default
            })
        });
        Self { level, file: var("SCM_LP_LOG_FILE"), source }
    }

    pub fn started(&self, control: &RunControl, req: &OptimizeRequestPayload) {
        if self.level >= LogLevel::Debug {
            self.write(LogLevel::Debug, "run_started", control, sizes(req));
        }
    }

    pub fn finished(
        &self,
        control: &RunControl,
        req: &OptimizeRequestPayload,
        result: &Result<OptimizeResponsePayload, OptimizerError>,
    ) {
        let stats = control.stats();
        let level = match result {
            Err(OptimizerError::Cancelled) => LogLevel::Warn,
            Err(_) => LogLevel::Error,
            Ok(_) if stats.time_limit_reached => LogLevel::Warn,
            Ok(_) => LogLevel::Info,
        };
        if self.level < level {
            return;
        }
        let mut fields = sizes(req);
        if let Ok(Value::Object(s)) = serde_json::to_value(&stats) {
            fields.extend(s);
        }
        fields.insert("elapsed_ms".into(), json!(((stats.formulation_ms + stats.solve_ms + stats.postprocess_ms) * 10.0).round() / 10.0));
        match result {
            Ok(r) => {
                fields.insert("status".into(), json!("optimal"));
                fields.insert("warnings".into(), json!(r.warnings.len()));
                if self.level >= LogLevel::Debug {
                    let mut codes = std::collections::BTreeMap::new();
                    r.warnings.iter().for_each(|w| *codes.entry(w.code.as_str()).or_insert(0) += 1);
                    fields.insert("warning_codes".into(), json!(codes));
                }
            }
            Err(e) => {
                let kind = match e {
                    OptimizerError::Cancelled => "cancelled",
                    OptimizerError::InvalidInput(_) => "invalid_input",
                    OptimizerError::SolverError { solver_message, .. } => {
                        fields.insert("solver_status".into(), json!(solver_message));
                        "solver_error"
                    }
                };
                fields.insert("status".into(), json!(kind));
                if self.level >= LogLevel::Debug {
                    fields.insert("error".into(), json!(e.to_string()));
                }
            }
        }
        self.write(level, "run_finished", control, fields);
    }

    fn write(&self, level: LogLevel, event: &str, control: &RunControl, fields: Map<String, Value>) {
        let mut line = Map::new();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        line.insert("time".into(), json!(utc(now)));
        line.insert("level".into(), json!(level.name()));
        line.insert("event".into(), json!(event));
        line.insert("source".into(), json!(self.source));
        line.insert("run_id".into(), json!(control.id()));
        line.extend(fields);
        let line = format!("{}\n", Value::Object(line));
        let to_file = |path: &String| {
            std::fs::OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| f.write_all(line.as_bytes()))
        };
        if let Some(path) = &self.file {
            match to_file(path) {
                Ok(()) => return,
                Err(e) => eprintln!("SCM_LP_LOG_FILE '{path}': {e}"),
            }
        }
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

/// `2026-01-05T09:30:00.123Z`
pub fn utc(since_epoch: Duration) -> String {
    chrono::DateTime::from_timestamp(since_epoch.as_secs() as i64, since_epoch.subsec_nanos())
        .map(|t| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// Size of the request, without any of its names or values.
fn sizes(req: &OptimizeRequestPayload) -> Map<String, Value> {
    let count = |n: usize| json!(n);
    let distinct = |f: fn(&crate::schema::FactRow) -> (&str, &str)| {
        req.facts.iter().map(f).collect::<std::collections::HashSet<_>>().len()
    };
    Map::from_iter([
        ("item_locations".to_string(), count(distinct(|r| (&r.location, &r.sku)))),
        ("weeks".to_string(), count(distinct(|r| (&r.week_start, "")))),
        ("routes".to_string(), count(req.transport_routes.len())),
        ("bom_rows".to_string(), count(req.bom.len())),
    ])
}
