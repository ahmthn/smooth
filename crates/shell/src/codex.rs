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
const CACHE_OK_SECS: u64 = 295;
const ERR_BACKOFF_SECS: [u64; 3] = [120, 300, 600];
const FORCE_MIN_SECS: u64 = 15;
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

struct Cache {
    checked_at: Instant,
    ttl: u64,
    err_streak: usize,
    last_ok: Option<Plan>,
}

struct SessionCache {
    path: PathBuf,
    len: u64,
    modified: i64,
    plan: Option<Plan>,
}

static IN_FLIGHT: Mutex<()> = Mutex::new(());
static KEPT: Mutex<Option<Cache>> = Mutex::new(None);
static SESSION_CACHE: Mutex<Option<SessionCache>> = Mutex::new(None);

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

fn meta(p: &Path) -> Option<(i64, u64)> {
    let m = p.metadata().ok()?;
    let at = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((at, m.len()))
}

fn read_session_file(f: &Path, at: i64, len: u64) -> Option<Plan> {
    let mut file = std::fs::File::open(f).ok()?;
    file.seek(SeekFrom::Start(len.saturating_sub(512 << 10))).ok()?;
    let mut b = vec![];
    file.read_to_end(&mut b).ok()?;
    usage::codex(&String::from_utf8_lossy(&b), at)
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
    let mut files: Vec<_> = days.take(6).flat_map(|d| newest(&d)).filter_map(|f| {
        let (at, len) = meta(&f)?;
        Some((at, len, f))
    }).collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let (top_at, top_len, top_path) = files.first()?;
    {
        let cached = SESSION_CACHE.lock().unwrap();
        if let Some(c) = cached.as_ref() {
            if c.path == *top_path && c.len == *top_len && c.modified == *top_at {
                return c.plan.clone();
            }
        }
    }
    let plan = files.iter().take(5).find_map(|(at, len, f)| read_session_file(f, *at, *len));
    *SESSION_CACHE.lock().unwrap() = Some(SessionCache {
        path: top_path.clone(),
        len: *top_len,
        modified: *top_at,
        plan: plan.clone(),
    });
    plan
}

fn pick_newest(a: Option<Plan>, b: Option<Plan>) -> Option<Plan> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x.seen >= y.seen { x } else { y }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Fast non-blocking check for whether live RPC cache is currently warm.
pub fn is_cached(force: bool) -> bool {
    let kept = KEPT.lock().unwrap();
    kept.as_ref().is_some_and(|c| {
        let limit = if force { FORCE_MIN_SECS.min(c.ttl) } else { c.ttl };
        c.checked_at.elapsed().as_secs() < limit
    })
}

/// Reads live Codex rate limits via `app-server` RPC, falling back to local session logs.
pub fn read(force: bool) -> Option<Plan> {
    let _guard = IN_FLIGHT.lock().unwrap();
    let (prev, err_streak) = {
        let kept = KEPT.lock().unwrap();
        if let Some(c) = kept.as_ref() {
            let elapsed = c.checked_at.elapsed().as_secs();
            let limit = if force { FORCE_MIN_SECS.min(c.ttl) } else { c.ttl };
            if elapsed < limit {
                return pick_newest(c.last_ok.clone(), from_sessions());
            }
            (c.last_ok.clone(), c.err_streak)
        } else {
            (None, 0)
        }
    };

    let live = codex_exe().and_then(|exe| live_rpc(&exe));
    let (ttl, next_streak, last_ok, out) = match live {
        Some(p) => (CACHE_OK_SECS, 0, Some(p.clone()), Some(p)),
        None => {
            let fallback = pick_newest(prev.clone(), from_sessions());
            let backoff = ERR_BACKOFF_SECS[err_streak.min(ERR_BACKOFF_SECS.len() - 1)];
            (backoff, err_streak.saturating_add(1), prev, fallback)
        }
    };
    *KEPT.lock().unwrap() = Some(Cache { checked_at: Instant::now(), ttl, err_streak: next_streak, last_ok });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(seen: i64) -> Plan {
        Plan { id: "codex".into(), name: "Codex".into(), maker: "Codex".into(), windows: vec![], seen, spare: 0 }
    }

    #[test]
    fn pick_newest_chooses_fresher_plan() {
        assert_eq!(pick_newest(Some(plan(100)), Some(plan(200))).unwrap().seen, 200);
        assert_eq!(pick_newest(Some(plan(300)), Some(plan(200))).unwrap().seen, 300);
        assert_eq!(pick_newest(None, Some(plan(50))).unwrap().seen, 50);
    }

    #[test]
    fn error_backoff_steps_and_caps() {
        assert_eq!(ERR_BACKOFF_SECS[0.min(ERR_BACKOFF_SECS.len() - 1)], 120);
        assert_eq!(ERR_BACKOFF_SECS[1.min(ERR_BACKOFF_SECS.len() - 1)], 300);
        assert_eq!(ERR_BACKOFF_SECS[5.min(ERR_BACKOFF_SECS.len() - 1)], 600);
    }
}
