//! Live Codex rate limits via `codex.exe app-server` JSON-RPC, with local session JSONL fallback.
use smooth_core::usage::{self, Plan};
use smooth_platform as os;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CACHE_OK_SECS: u64 = 60;
const CACHE_ERR_SECS: u64 = 30;
const FORCE_MIN_SECS: u64 = 10;
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

struct Cache {
    checked_at: Instant,
    ttl: u64,
    last_ok: Option<Plan>,
}

static IN_FLIGHT: Mutex<()> = Mutex::new(());
static KEPT: Mutex<Option<Cache>> = Mutex::new(None);

fn vendor_codex_exe(npm_root: &Path) -> Option<PathBuf> {
    let candidates = [
        npm_root.join(r"node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe"),
        npm_root.join(r"node_modules\@openai\codex\node_modules\@openai\codex-win32-arm64\vendor\aarch64-pc-windows-msvc\bin\codex.exe"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn codex_exe() -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        let mut cmd_dirs = vec![];
        for dir in std::env::split_paths(&paths) {
            let exe = dir.join("codex.exe");
            if exe.is_file() {
                return Some(exe);
            }
            if dir.join("codex.cmd").is_file() {
                cmd_dirs.push(dir);
            }
        }
        for dir in cmd_dirs {
            if let Some(exe) = vendor_codex_exe(&dir) {
                return Some(exe);
            }
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let npm = PathBuf::from(appdata).join("npm");
        if let Some(exe) = vendor_codex_exe(&npm) {
            return Some(exe);
        }
    }
    None
}

fn live_rpc(exe: &Path) -> Option<Plan> {
    let mut child = Command::new(exe)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let write_ok = stdin
        .write_all(
            concat!(
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"smooth\",\"version\":\"0.1.0\"}}}\n",
                "{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"account/rateLimits/read\",\"params\":{}}\n",
            )
            .as_bytes(),
        )
        .and_then(|()| stdin.flush())
        .is_ok();

    let mut result = None;
    if write_ok {
        let deadline = Instant::now() + RPC_TIMEOUT;
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(rem) {
                Ok(line) => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                        if v.get("id").and_then(serde_json::Value::as_i64) == Some(2) {
                            result = usage::codex_rpc(&line, os::util::now());
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
    }

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn age(p: &Path) -> Option<i64> {
    Some(p.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

fn from_sessions() -> Option<Plan> {
    let root = PathBuf::from(std::env::var_os("USERPROFILE")?).join(r".codex\sessions");
    let newest = |p: &PathBuf| {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect();
        v.sort();
        v.reverse();
        v
    };
    let days = newest(&root)
        .into_iter()
        .take(2)
        .flat_map(|y| newest(&y).into_iter().take(2))
        .flat_map(|m| newest(&m).into_iter().take(4));
    let mut files: Vec<_> = days.take(6).flat_map(|d| newest(&d)).filter_map(|f| Some((age(&f)?, f))).collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.iter().take(5).find_map(|(at, f)| {
        let mut f = std::fs::File::open(f).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(512 << 10))).ok()?;
        let mut b = vec![];
        f.read_to_end(&mut b).ok()?;
        usage::codex(&String::from_utf8_lossy(&b), *at)
    })
}

fn pick_newest(a: Option<Plan>, b: Option<Plan>) -> Option<Plan> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x.seen >= y.seen { x } else { y }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Reads live Codex rate limits via `app-server` RPC, falling back to local session logs.
pub fn read(force: bool) -> Option<Plan> {
    let _guard = IN_FLIGHT.lock().unwrap();
    let prev = {
        let kept = KEPT.lock().unwrap();
        if let Some(c) = kept.as_ref() {
            let elapsed = c.checked_at.elapsed().as_secs();
            let limit = if force { FORCE_MIN_SECS.min(c.ttl) } else { c.ttl };
            if elapsed < limit {
                return pick_newest(c.last_ok.clone(), from_sessions());
            }
            c.last_ok.clone()
        } else {
            None
        }
    };

    let live = codex_exe().and_then(|exe| live_rpc(&exe));
    let (ttl, last_ok, out) = match live {
        Some(p) => (CACHE_OK_SECS, Some(p.clone()), Some(p)),
        None => {
            let fallback = pick_newest(prev.clone(), from_sessions());
            (CACHE_ERR_SECS, prev, fallback)
        }
    };
    *KEPT.lock().unwrap() = Some(Cache { checked_at: Instant::now(), ttl, last_ok });
    out
}
