use siv_ir::backend::{BackendFindingLine, BackendInput};
use siv_ir::manifest::{BackendExecution, BackendManifest};
use siv_ir::verdict::{BackendVerdict, ErrorDetail, ErrorKind, Finding, L2Tier, VerdictStatus};
use siv_store::sha256_hex;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use wasmtime::{
    Caller, Config, Engine, Linker, Module, ResourceLimiter, Store, StoreLimits,
    StoreLimitsBuilder, Trap,
};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::preview1::{self, WasiP1Ctx};
use wasmtime_wasi::{Deterministic, HostMonotonicClock, HostWallClock, WasiCtxBuilder};

const MAX_STDOUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 32 * 1024;
pub(crate) const STDERR_EXCERPT_LIMIT: usize = 1024;

/// Linear-memory budget of one Back-end instance when `backend.toml` has no `memory_limit_mb`.
pub const DEFAULT_MEMORY_LIMIT_MB: u64 = 256;
/// Largest `memory_limit_mb` a manifest may request (a wasm32 module addresses at most 4 GiB).
pub const MAX_MEMORY_LIMIT_MB: u64 = 4096;
/// Table-element budget (indirect-call tables, `funcref`s) of one Back-end instance.
const TABLE_ELEMENTS_LIMIT: usize = 100_000;
/// A Back-end is exactly one core module: one instance, a handful of tables / memories.
const INSTANCES_LIMIT: usize = 1;
const TABLES_LIMIT: usize = 16;
const MEMORIES_LIMIT: usize = 4;

/// Granularity of the wall-clock epoch ticker enforcing `timeout_ms`.
const EPOCH_TICK_MS: u64 = 25;

/// `wasi_snapshot_preview1` errno `ENOSYS`.
const WASI_ENOSYS: i32 = 52;

/// Fixed `wasi:random/insecure-seed` value.
const DETERMINISTIC_INSECURE_SEED: u128 = 0x5349_565f_5741_5349_5f53_4545_445f_7631;

/// Environment variable overriding the directory of the compiled-module cache. An empty value
/// disables the cache.
pub const MODULE_CACHE_ENV: &str = "SIV_WASM_CACHE_DIR";
const CACHE_MAGIC: &str = "SIV-CWASM-v1";
/// Part of every cache key, next to the engine's own compatibility hash.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const CACHE_KEY_VERSION: &str = "siv-runner/wasmtime-36.0.25/pulley64/v4";
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
const CACHE_KEY_VERSION: &str = "siv-runner/wasmtime-36.0.25/v3";

/// Deterministic randomness: `random_get` returns the bytes `0, 1, 2, ..., 255, 0, 1, ...`, so a
/// Back-end can neither depend on nor leak host entropy.
///
/// `wasmtime-wasi` draws one 32-bit word per requested byte and keeps its low byte, so the
/// cycle spells each wanted byte as the last of four.
fn deterministic_random() -> Deterministic {
    Deterministic::new((0..=255u8).flat_map(|v| [0, 0, 0, v]).collect())
}

/// Wall clock frozen at the Unix epoch: the guest cannot tell when it runs.
struct FrozenWallClock;

impl HostWallClock for FrozenWallClock {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

/// Monotonic clock frozen at 0: elapsed time is always 0 ns, so timing is unobservable.
struct FrozenMonotonicClock;

impl HostMonotonicClock for FrozenMonotonicClock {
    fn resolution(&self) -> u64 {
        1
    }
    fn now(&self) -> u64 {
        0
    }
}

/// Host state of one Back-end run: the (deterministic) WASI context and the resource limiter.
struct HostState {
    wasi: WasiP1Ctx,
    limiter: BackendLimiter,
}

/// `wasmtime` [`StoreLimits`] plus a record of the first memory request that exceeded the
/// budget, so the verdict is `memory limit exceeded` however the guest reacts to the refusal
/// (trap, `unreachable` after a failed allocation, or even carrying on).
struct BackendLimiter {
    limits: StoreLimits,
    memory_limit_bytes: usize,
    allocated: usize,
    last_growth: usize,
    memory_exceeded: Option<(usize, usize)>,
}

impl BackendLimiter {
    fn new(memory_limit_bytes: usize) -> Self {
        Self {
            limits: StoreLimitsBuilder::new()
                .memory_size(memory_limit_bytes)
                .table_elements(TABLE_ELEMENTS_LIMIT)
                .instances(INSTANCES_LIMIT)
                .tables(TABLES_LIMIT)
                .memories(MEMORIES_LIMIT)
                .build(),
            memory_limit_bytes,
            allocated: 0,
            last_growth: 0,
            memory_exceeded: None,
        }
    }
}

impl ResourceLimiter for BackendLimiter {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        // Wasmtime supplies per-memory sizes. Charge only the delta, including
        // initial allocations. On failure it synchronously calls memory_grow_failed.
        let delta = desired.saturating_sub(current);
        let total = self.allocated.saturating_add(delta);
        if total > self.memory_limit_bytes {
            self.memory_exceeded.get_or_insert((total, self.allocated));
            return Err(wasmtime::Error::msg(format!(
                "memory limit exceeded: growing aggregate linear memory to {total} bytes (limit {} bytes)",
                self.memory_limit_bytes
            )));
        }
        let allowed = self.limits.memory_growing(current, desired, maximum)?;
        if allowed {
            self.last_growth = delta;
            self.allocated = total;
        }
        Ok(allowed)
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.allocated -= std::mem::take(&mut self.last_growth);
        self.limits.memory_grow_failed(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.limits.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.limits.table_grow_failed(error)
    }

    fn instances(&self) -> usize {
        self.limits.instances()
    }

    fn tables(&self) -> usize {
        self.limits.tables()
    }

    fn memories(&self) -> usize {
        self.limits.memories()
    }
}

/// Knobs of [`run_wasm_backend_with`] (tests and embedders); [`run_wasm_backend`] uses
/// [`WasmRunOptions::from_env`].
#[derive(Debug, Clone, Default)]
pub struct WasmRunOptions {
    /// Directory of the compiled-module cache; `None` compiles on every run.
    pub module_cache_dir: Option<PathBuf>,
}

impl WasmRunOptions {
    /// Cache directory from [`MODULE_CACHE_ENV`], else the per-user cache directory
    /// (`$XDG_CACHE_HOME/siv/wasm`, `~/.cache/siv/wasm`, `%LOCALAPPDATA%\siv\wasm`).
    ///
    /// It is deliberately **not** a project-local directory (ADR-005 Amendment 2): a cached
    /// module is native code that is loaded with `Module::deserialize`, so a repository must
    /// never be able to ship one. Point the variable at `.siv/cache/wasm` for a project you
    /// trust.
    pub fn from_env() -> Self {
        let module_cache_dir = match std::env::var_os(MODULE_CACHE_ENV) {
            Some(v) if v.is_empty() => None,
            Some(v) => Some(PathBuf::from(v)),
            None => default_user_cache_dir(),
        };
        Self { module_cache_dir }
    }
}

fn default_user_cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        })
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })?;
    Some(base.join("siv").join("wasm"))
}

/// Executes a `programmatic` WASM/WASI (`wasm32-wasip1`) Back-end inside `wasmtime` with **zero
/// disk access, zero network access, zero inherited env vars/args**, deterministic clocks and
/// randomness, a linear-memory budget, and a strict wall-clock epoch timeout (ADR-005 & ADR-010).
pub fn run_wasm_backend(
    backend_dir: &Path,
    manifest: &BackendManifest,
    input: &BackendInput,
    l2_tier: L2Tier,
) -> BackendVerdict {
    run_wasm_backend_with(
        backend_dir,
        manifest,
        input,
        l2_tier,
        &WasmRunOptions::from_env(),
    )
}

/// [`run_wasm_backend`] with explicit [`WasmRunOptions`].
pub fn run_wasm_backend_with(
    backend_dir: &Path,
    manifest: &BackendManifest,
    input: &BackendInput,
    l2_tier: L2Tier,
    options: &WasmRunOptions,
) -> BackendVerdict {
    let start = Instant::now();
    let timeout_ms = manifest.timeout_ms.max(50);
    let fail = |kind: ErrorKind, msg: String| {
        error_verdict(
            manifest,
            l2_tier,
            kind,
            start.elapsed().as_millis() as u64,
            msg,
        )
    };

    let BackendExecution::Programmatic { entry: entry_rel } = &manifest.execution else {
        return fail(
            ErrorKind::Crash,
            "run_wasm_backend called on non-programmatic Back-end".to_string(),
        );
    };
    if Path::new(entry_rel).is_absolute() {
        return fail(
            ErrorKind::Crash,
            format!("WASM entry path '{entry_rel}' must be relative to the Back-end directory"),
        );
    }
    let wasm_path = backend_dir.join(entry_rel);
    if !wasm_path.is_file() {
        return fail(
            ErrorKind::Crash,
            format!("WASM module not found at '{}'", wasm_path.display()),
        );
    }
    let (Ok(canon_dir), Ok(canon_wasm)) = (backend_dir.canonicalize(), wasm_path.canonicalize())
    else {
        return fail(
            ErrorKind::Crash,
            format!("cannot resolve WASM module path '{}'", wasm_path.display()),
        );
    };
    if !canon_wasm.starts_with(&canon_dir) {
        return fail(
            ErrorKind::Crash,
            format!(
                "WASM entry path '{entry_rel}' escapes Back-end directory '{}'",
                backend_dir.display()
            ),
        );
    }

    let memory_limit_mb = manifest.memory_limit_mb.unwrap_or(DEFAULT_MEMORY_LIMIT_MB);
    if memory_limit_mb == 0 || memory_limit_mb > MAX_MEMORY_LIMIT_MB {
        return fail(
            ErrorKind::Crash,
            format!(
                "invalid `memory_limit_mb = {memory_limit_mb}` in the Back-end manifest: must be \
                 between 1 and {MAX_MEMORY_LIMIT_MB} (default {DEFAULT_MEMORY_LIMIT_MB})"
            ),
        );
    }
    let memory_limit_bytes = usize::try_from(memory_limit_mb * 1024 * 1024).unwrap_or(usize::MAX);

    let shared = match shared_engine() {
        Ok(s) => s,
        Err(e) => {
            return fail(
                ErrorKind::Crash,
                format!("wasmtime engine init failed: {e}"),
            );
        }
    };
    let engine = &shared.engine;

    let module = match load_module(engine, &canon_wasm, options.module_cache_dir.as_deref()) {
        Ok(m) => m,
        Err(e) => return fail(ErrorKind::Crash, format!("failed loading WASM module: {e}")),
    };

    let input_bytes = match serde_json::to_vec(input) {
        Ok(b) => b,
        Err(e) => {
            return fail(
                ErrorKind::InvalidOutput,
                format!("failed serializing BackendInput for WASM backend: {e}"),
            );
        }
    };
    let stdout_pipe = MemoryOutputPipe::new(MAX_STDOUT_BYTES);
    let stderr_pipe = MemoryOutputPipe::new(MAX_STDERR_BYTES);

    // The guest's whole world: stdin/stdout/stderr pipes. No preopened dirs, no env vars, no
    // args, no sockets, frozen clocks, a fixed random stream.
    let wasi_ctx = WasiCtxBuilder::new()
        .stdin(MemoryInputPipe::new(input_bytes))
        .stdout(stdout_pipe.clone())
        .stderr(stderr_pipe.clone())
        .wall_clock(FrozenWallClock)
        .monotonic_clock(FrozenMonotonicClock)
        .secure_random(deterministic_random())
        .insecure_random(deterministic_random())
        .insecure_random_seed(DETERMINISTIC_INSECURE_SEED)
        .allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false)
        .build_p1();

    let mut store: Store<HostState> = Store::new(
        engine,
        HostState {
            wasi: wasi_ctx,
            limiter: BackendLimiter::new(memory_limit_bytes),
        },
    );
    store.limiter(|s| &mut s.limiter);
    let _epoch_guard = EpochGuard::enter(shared);
    // +1 guards against the shared ticker already being mid-sleep when this run starts.
    store.set_epoch_deadline(timeout_ms.div_ceil(EPOCH_TICK_MS).max(1) + 1);

    let mut linker: Linker<HostState> = Linker::new(engine);
    if let Err(e) = preview1::add_to_linker_sync(&mut linker, |s: &mut HostState| &mut s.wasi) {
        return fail(ErrorKind::Crash, format!("WASI linker setup failed: {e}"));
    }
    // `poll_oneoff` would sleep the *host* thread for as long as the guest asks (epoch
    // interruption cannot preempt a host call), and there is no time to wait for anyway:
    // the clocks are frozen. It is refused with ENOSYS instead of being able to hang the run.
    linker.allow_shadowing(true);
    if let Err(e) = linker.func_wrap(
        "wasi_snapshot_preview1",
        "poll_oneoff",
        |_: Caller<'_, HostState>, _subs: i32, _events: i32, _n: i32, _out: i32| -> i32 {
            WASI_ENOSYS
        },
    ) {
        return fail(ErrorKind::Crash, format!("WASI linker setup failed: {e}"));
    }

    let exec_result = catch_unwind(AssertUnwindSafe(
        || -> std::result::Result<(), wasmtime::Error> {
            let instance = linker.instantiate(&mut store, &module)?;
            let start_fn = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
            start_fn.call(&mut store, ())?;
            Ok(())
        },
    ));

    drop(_epoch_guard);
    let elapsed_ms = start.elapsed().as_millis() as u64;

    let stderr_bytes = stderr_pipe.contents();
    let stderr_excerpt = truncate_stderr(&String::from_utf8_lossy(&stderr_bytes));
    let with_stderr = |msg: String| {
        if stderr_excerpt.is_empty() {
            msg
        } else {
            format!("{msg} | stderr: {stderr_excerpt}")
        }
    };

    // A refused memory request is an ERROR however the guest reacted to the refusal: a Back-end
    // that survived it may have degraded its answer, so no PASS/FAIL is trusted.
    if let Some((desired, current)) = store.data().limiter.memory_exceeded {
        return error_verdict(
            manifest,
            l2_tier,
            ErrorKind::Crash,
            elapsed_ms,
            with_stderr(format!(
                "memory limit exceeded: the Back-end tried to grow its linear memory from \
                 {current} to {desired} bytes, over its {memory_limit_mb} MiB budget \
                 (`memory_limit_mb` in backend.toml, default {DEFAULT_MEMORY_LIMIT_MB})"
            )),
        );
    }

    let exec_result = match exec_result {
        Ok(r) => r,
        Err(panic) => {
            let what = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            return error_verdict(
                manifest,
                l2_tier,
                ErrorKind::Crash,
                elapsed_ms,
                format!("the WASM runtime panicked while running the Back-end: {what}"),
            );
        }
    };

    if let Err(err) = exec_result {
        // Clean WASI `exit(0)` is success; anything else is a timeout, a trap or a crash.
        if let Some(exit) = err.downcast_ref::<wasmtime_wasi::I32Exit>() {
            if exit.0 != 0 {
                return error_verdict(
                    manifest,
                    l2_tier,
                    ErrorKind::Crash,
                    elapsed_ms,
                    format!("WASM module exited with code {}: {stderr_excerpt}", exit.0),
                );
            }
        } else {
            let (kind, msg) = match err.downcast_ref::<Trap>() {
                Some(Trap::Interrupt) => (
                    ErrorKind::Timeout,
                    format!(
                        "timeout: the WASM Back-end did not finish within {timeout_ms} ms \
                         (interrupted by the epoch deadline)"
                    ),
                ),
                Some(trap) => (ErrorKind::Crash, format!("trap: {trap}")),
                None => (ErrorKind::Crash, format!("{err:#}")),
            };
            return error_verdict(manifest, l2_tier, kind, elapsed_ms, with_stderr(msg));
        }
    }

    let stdout_bytes = stdout_pipe.contents();
    let stdout_str = String::from_utf8_lossy(&stdout_bytes);
    let mut bv = parse_backend_findings(manifest, l2_tier, &stdout_str, elapsed_ms);
    if bv.status != VerdictStatus::Error {
        bv.entities_evaluated = Some(input.entities.len());
        bv.coverage_kind = siv_ir::verdict::CoverageKind::Entities;
    }
    bv
}

struct EpochState {
    active: Mutex<usize>,
    wake: Condvar,
}

struct SharedEngine {
    engine: Engine,
    state: Arc<EpochState>,
}

struct EpochGuard(&'static EpochState);

impl EpochGuard {
    fn enter(shared: &'static SharedEngine) -> Self {
        let mut count = shared
            .state
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *count += 1;
        if *count == 1 {
            shared.state.wake.notify_one();
        }
        Self(&shared.state)
    }
}

impl Drop for EpochGuard {
    fn drop(&mut self) {
        let mut count = self.0.active.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
    }
}

fn shared_engine() -> Result<&'static SharedEngine, String> {
    static ENGINE: OnceLock<Result<SharedEngine, String>> = OnceLock::new();
    match ENGINE.get_or_init(|| {
        let engine = new_engine().map_err(|e| format!("{e}"))?;
        let state = Arc::new(EpochState {
            active: Mutex::new(0),
            wake: Condvar::new(),
        });
        let ticker_engine = engine.clone();
        let ticker_state = Arc::clone(&state);
        thread::Builder::new()
            .name("siv-wasm-epoch-ticker".to_string())
            .spawn(move || {
                loop {
                    let mut count = ticker_state
                        .active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    while *count == 0 {
                        count = ticker_state
                            .wake
                            .wait(count)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                    drop(count);
                    thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
                    let count = ticker_state
                        .active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if *count > 0 {
                        ticker_engine.increment_epoch();
                    }
                }
            })
            .map_err(|e| format!("failed spawning WASM epoch ticker thread: {e}"))?;
        Ok(SharedEngine { engine, state })
    }) {
        Ok(shared) => Ok(shared),
        Err(e) => Err(e.clone()),
    }
}

fn new_engine() -> wasmtime::Result<Engine> {
    let mut cfg = Config::new();
    // Apple Silicon hardened runtime forbids unsigned native JIT pages.
    // Compile to interpreted bytecode, with no fallback to native code.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    cfg.target("pulley64")?;
    // Wasmtime 36 does not invoke ResourceLimiter for shared memories.
    cfg.wasm_threads(false);
    cfg.epoch_interruption(true);
    // Floating-point NaN payloads are otherwise platform dependent.
    cfg.cranelift_nan_canonicalization(true);
    Engine::new(&cfg)
}

/// Loads (and, with a cache directory, caches) the compiled module.
///
/// The cache holds `Module::serialize` output keyed by the SHA-256 of the module file, the
/// engine's compile-compatibility hash and a version tag. Every entry carries the SHA-256 of its
/// payload, which is verified **before** the native code is deserialized; a missing, truncated,
/// corrupted or engine-incompatible entry is ignored and the module is recompiled. The cache
/// must be trusted: a valid digest does not bind the payload to the intended module.
/// Cache I/O failures never fail the run.
fn load_module(
    engine: &Engine,
    wasm_path: &Path,
    cache_dir: Option<&Path>,
) -> std::result::Result<Module, String> {
    let bytes = std::fs::read(wasm_path).map_err(|e| e.to_string())?;
    let Some(dir) = cache_dir.filter(|d| private_cache_dir(d)) else {
        return Module::new(engine, &bytes).map_err(|e| format!("{e:#}"));
    };

    let entry = dir.join(format!("{}.cwasm", cache_key(engine, &bytes)));
    if let Some(module) = read_cache_entry(engine, &entry) {
        return Ok(module);
    }
    let module = Module::new(engine, &bytes).map_err(|e| format!("{e:#}"))?;
    if let Ok(serialized) = module.serialize() {
        write_cache_entry(dir, &entry, &serialized);
    }
    Ok(module)
}

fn cache_key(engine: &Engine, module_bytes: &[u8]) -> String {
    let mut h = DefaultHasher::new();
    engine.precompile_compatibility_hash().hash(&mut h);
    let mut material = module_bytes.to_vec();
    material.extend_from_slice(CACHE_KEY_VERSION.as_bytes());
    material.extend_from_slice(&h.finish().to_le_bytes());
    sha256_hex(&material)
}

// Cached modules are native code. Reject symlink components and directories
// writable by other accounts. A sticky root-owned ancestor such as /tmp is
// acceptable only with an owned, private cache below it. The caller must still
// choose a trusted location, never a checkout or a restored third-party cache.
#[cfg(unix)]
fn private_cache_dir(dir: &Path) -> bool {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::Component;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !dir.is_absolute() || dir.parent().is_none() {
        return false;
    }
    let mut path = PathBuf::new();
    for part in dir.components() {
        if !matches!(part, Component::RootDir | Component::Normal(_)) {
            return false;
        }
        path.push(part);
        if let Err(e) = path.symlink_metadata() {
            if e.kind() != std::io::ErrorKind::NotFound {
                return false;
            }
            let _ = std::fs::DirBuilder::new().mode(0o700).create(&path);
        }
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if !meta.is_dir() || (meta.uid() != uid && meta.uid() != 0) {
            return false;
        }
        if path == dir {
            return meta.uid() == uid && meta.mode() & 0o077 == 0;
        }
        if meta.mode() & 0o022 != 0 && !(meta.uid() == 0 && meta.mode() & 0o1000 != 0) {
            return false;
        }
    }
    false
}

#[cfg(not(unix))]
fn private_cache_dir(_: &Path) -> bool {
    // No ownership/ACL policy for this platform. Compile from source.
    false
}

#[cfg(unix)]
fn private_cache_bytes(entry: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(entry)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(not(unix))]
fn private_cache_bytes(_: &Path) -> Option<Vec<u8>> {
    None
}

fn read_cache_entry(engine: &Engine, entry: &Path) -> Option<Module> {
    let raw = private_cache_bytes(entry)?;
    let split = raw.iter().position(|b| *b == b'\n')?;
    let header = std::str::from_utf8(&raw[..split]).ok()?;
    let payload = &raw[split + 1..];
    let digest = header.strip_prefix(CACHE_MAGIC)?.strip_prefix(" sha256=")?;
    if digest != sha256_hex(payload) {
        return None;
    }
    // SAFETY: this assumes a trusted, private user cache populated only by this
    // runner. The digest detects corruption, not deliberate changes by its owner.
    // Wasmtime also checks engine compatibility before loading native code.
    unsafe { Module::deserialize(engine, payload).ok() }
}

fn write_cache_entry(dir: &Path, entry: &Path, serialized: &[u8]) {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if !private_cache_dir(dir) {
        return;
    }
    let mut content = format!("{CACHE_MAGIC} sha256={}\n", sha256_hex(serialized)).into_bytes();
    content.extend_from_slice(serialized);
    // Write to a private temp name and rename: concurrent runs never see a half-written entry.
    let tmp = dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let Ok(mut file) = options.open(&tmp) else {
        return;
    };
    if file.write_all(&content).is_err() || std::fs::rename(&tmp, entry).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Maximum number of characters of an offending stdout line quoted in an
/// `invalid_output` message (keeps verdict payloads bounded).
const OUTPUT_LINE_EXCERPT_CHARS: usize = 160;

/// Parses a Back-end's stdout under the ADR-005 closing-protocol grammar
/// (Amendment 1). Shared by the programmatic (WASM) and formal runners.
///
/// ```text
/// stdout    := record* done            (blank lines are ignored everywhere)
/// record    := finding-line            (one JSON object per line)
/// finding   := {"kind":"finding"?, "entity_id", "message", "source_file"?, "line"?, "trace"?}
/// done      := {"kind":"done","status":"pass"|"fail"}   (exactly one, the LAST non-empty line)
/// ```
///
/// Fail-closed rules, all reported as `ERROR` / `invalid_output`:
/// * no `done` record (empty or truncated stdout);
/// * any non-empty line after `done` (including a second `done`);
/// * `done.status` other than `"pass"` / `"fail"`, or extra fields on `done`;
/// * a `kind` other than `"finding"` / `"done"` (an absent `kind` is an untagged finding);
/// * `status:"pass"` with >= 1 finding, or `status:"fail"` with 0 findings.
pub(crate) fn parse_backend_findings(
    manifest: &BackendManifest,
    l2_tier: L2Tier,
    stdout_str: &str,
    elapsed_ms: u64,
) -> BackendVerdict {
    let invalid =
        |msg: String| error_verdict(manifest, l2_tier, ErrorKind::InvalidOutput, elapsed_ms, msg);

    let mut findings = Vec::new();
    let mut done: Option<(usize, DoneStatus)> = None;
    for (idx, line) in stdout_str.lines().enumerate() {
        let lineno = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((done_line, _)) = done {
            return invalid(format!(
                "stdout line {lineno} follows the closing `done` record (line {done_line}); \
                 `done` must be the last non-empty stdout line and appear exactly once: {}",
                excerpt_line(trimmed)
            ));
        }
        let value: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                return invalid(format!(
                    "invalid JSONL at stdout line {lineno}: {e}; line: {}",
                    excerpt_line(trimmed)
                ));
            }
        };
        let kind = match value.get("kind") {
            None => None,
            Some(serde_json::Value::String(k)) => Some(k.as_str()),
            Some(other) => {
                return invalid(format!(
                    "stdout line {lineno}: `kind` must be a string (\"finding\" or \"done\"), \
                     got {}",
                    excerpt_line(&other.to_string())
                ));
            }
        };
        match kind {
            Some("done") => match serde_json::from_value::<DoneRecord>(value) {
                Ok(rec) => match rec.status.as_str() {
                    "pass" => done = Some((lineno, DoneStatus::Pass)),
                    "fail" => done = Some((lineno, DoneStatus::Fail)),
                    other => {
                        return invalid(format!(
                            "stdout line {lineno}: `done` status must be \"pass\" or \"fail\", \
                             got \"{}\"",
                            excerpt_line(other)
                        ));
                    }
                },
                Err(e) => {
                    return invalid(format!(
                        "malformed `done` record at stdout line {lineno}: {e}; expected \
                         {{\"kind\":\"done\",\"status\":\"pass\"|\"fail\"}}, got {}",
                        excerpt_line(trimmed)
                    ));
                }
            },
            // An absent `kind` is accepted as an (untagged) finding for compatibility with
            // pre-amendment Back-ends; the mandatory `done` record is what fails closed.
            None | Some("finding") => match serde_json::from_value::<BackendFindingLine>(value) {
                Ok(fl) => {
                    let mut msg = fl.message;
                    if !fl.trace.is_empty() {
                        msg.push_str(&format!(" [trace: {}]", fl.trace.join(" -> ")));
                    }
                    findings.push(Finding {
                        evidence: Default::default(),
                        rule: manifest.rule.clone(),
                        entity_id: fl.entity_id,
                        // A Back-end reports only `entity_id` (ADR-005): never invent a tuple.
                        tuple: Vec::new(),
                        tuple_snapshots: Vec::new(),
                        fingerprint: String::new(),
                        message: msg,
                        source_file: fl.source_file,
                        line: fl.line,
                    });
                }
                Err(e) => {
                    return invalid(format!(
                        "invalid finding at stdout line {lineno}: {e}; expected an object with \
                         `entity_id` and `message` (optional `source_file`, `line`, `trace`), \
                         got {}",
                        excerpt_line(trimmed)
                    ));
                }
            },
            Some(other) => {
                return invalid(format!(
                    "unknown record kind \"{}\" at stdout line {lineno}; expected \"finding\" \
                     or \"done\"",
                    excerpt_line(other)
                ));
            }
        }
    }

    let Some((done_line, declared)) = done else {
        let seen = if stdout_str.trim().is_empty() {
            "stdout was empty".to_string()
        } else {
            format!(
                "stdout ended after {} finding record(s) without it (truncated or crashed backend?)",
                findings.len()
            )
        };
        return invalid(format!(
            "missing closing record: every backend must end stdout with \
             {{\"kind\":\"done\",\"status\":\"pass\"|\"fail\"}}; {seen}"
        ));
    };

    let status = match (declared, findings.is_empty()) {
        (DoneStatus::Pass, true) => VerdictStatus::Pass,
        (DoneStatus::Fail, false) => VerdictStatus::Fail,
        (DoneStatus::Pass, false) => {
            return invalid(format!(
                "contradictory output: `done` (line {done_line}) says status \"pass\" but {} \
                 finding(s) were emitted",
                findings.len()
            ));
        }
        (DoneStatus::Fail, true) => {
            return invalid(format!(
                "contradictory output: `done` (line {done_line}) says status \"fail\" but no \
                 findings were emitted"
            ));
        }
    };

    BackendVerdict {
        backend_id: manifest.id.clone(),
        rule: manifest.rule.clone(),
        regime: manifest.regime,
        l2_tier,
        status,
        blocking_no_evidence: false,
        findings,
        error: None,
        blind_spots: manifest.blind_spots.clone(),
        entities_evaluated: None,
        coverage_kind: siv_ir::verdict::CoverageKind::Unknown,
    }
}

#[derive(Clone, Copy)]
enum DoneStatus {
    Pass,
    Fail,
}

/// Closing protocol record (`{"kind":"done","status":"pass|fail"}`), ADR-005 Amendment 1.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneRecord {
    #[allow(dead_code)]
    kind: String,
    status: String,
}

/// Quotes at most [`OUTPUT_LINE_EXCERPT_CHARS`] characters of `s` (never splits a char).
fn excerpt_line(s: &str) -> String {
    match s.char_indices().nth(OUTPUT_LINE_EXCERPT_CHARS) {
        Some((cut, _)) => format!("{}... (truncated)", &s[..cut]),
        None => s.to_string(),
    }
}

pub(crate) fn error_verdict(
    manifest: &BackendManifest,
    l2_tier: L2Tier,
    kind: ErrorKind,
    elapsed_ms: u64,
    stderr_excerpt: String,
) -> BackendVerdict {
    BackendVerdict {
        backend_id: manifest.id.clone(),
        rule: manifest.rule.clone(),
        regime: manifest.regime,
        l2_tier,
        status: VerdictStatus::Error,
        blocking_no_evidence: false,
        findings: Vec::new(),
        error: Some(ErrorDetail {
            kind,
            backend_id: manifest.id.clone(),
            elapsed_ms,
            timeout_ms: manifest.timeout_ms,
            stderr_excerpt: truncate_stderr(&stderr_excerpt),
        }),
        blind_spots: manifest.blind_spots.clone(),
        entities_evaluated: None,
        coverage_kind: siv_ir::verdict::CoverageKind::Unknown,
    }
}

/// Trims `s` and caps it at [`STDERR_EXCERPT_LIMIT`] bytes, cutting at the nearest
/// UTF-8 character boundary at or below the limit (never panics on multi-byte text).
pub(crate) fn truncate_stderr(s: &str) -> String {
    let t = s.trim();
    if t.len() <= STDERR_EXCERPT_LIMIT {
        t.to_string()
    } else {
        format!(
            "{}... (truncated)",
            &t[..t.floor_char_boundary(STDERR_EXCERPT_LIMIT)]
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WAT module whose `_start` writes exactly `stdout` to fd 1.
    fn wat_emitting(stdout: &str) -> String {
        let data: String = stdout.bytes().map(|b| format!("\\{b:02x}")).collect();
        let len: String = (stdout.len() as u32)
            .to_le_bytes()
            .iter()
            .map(|b| format!("\\{b:02x}"))
            .collect();
        format!(
            r#"(module
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\80\00\00\00{len}")
  (data (i32.const 128) "{data}")
  (func (export "_start")
    (drop (call $fd_write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))))
"#
        )
    }

    const PASS_OUT: &str = "{\"kind\":\"done\",\"status\":\"pass\"}\n";
    const FAIL_OUT: &str = "{\"kind\":\"finding\",\"entity_id\":\"e\",\"message\":\"m\"}\n{\"kind\":\"done\",\"status\":\"fail\"}\n";

    fn scratch(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "siv_wasm_{tag}_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        d.canonicalize().unwrap()
    }

    fn manifest() -> BackendManifest {
        serde_json::from_value(serde_json::json!({
            "id": "cache-test", "rule": "t.rule", "regime": "exact_static",
            "timeout_ms": 5000, "kind": "programmatic", "entry": "b.wat",
        }))
        .unwrap()
    }

    fn input() -> BackendInput {
        BackendInput {
            schema_version: siv_ir::backend::BACKEND_SCHEMA_VERSION,
            rule: "t.rule".into(),
            params: Default::default(),
            entities: vec![],
            relations: vec![],
        }
    }

    fn run(dir: &Path, cache: &Path) -> BackendVerdict {
        run_wasm_backend_with(
            dir,
            &manifest(),
            &input(),
            L2Tier::Empirical,
            &WasmRunOptions {
                module_cache_dir: Some(cache.to_path_buf()),
            },
        )
    }

    fn only_entry(cache: &Path) -> PathBuf {
        let entries: Vec<PathBuf> = std::fs::read_dir(cache)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "cwasm"))
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries.into_iter().next().unwrap()
    }

    fn entry_bytes(serialized: &[u8]) -> Vec<u8> {
        let mut v = format!("{CACHE_MAGIC} sha256={}\n", sha256_hex(serialized)).into_bytes();
        v.extend_from_slice(serialized);
        v
    }

    #[cfg(unix)]
    #[test]
    fn native_cache_requires_private_directories_and_regular_private_files() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = scratch("private");
        let cache = dir.join("cache");
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        std::fs::write(dir.join("b.wat"), wat_emitting(PASS_OUT)).unwrap();
        assert_eq!(run(&dir, &cache).status, VerdictStatus::Pass);
        let file = only_entry(&cache);
        assert_eq!(mode(&cache), 0o700);
        assert_eq!(mode(&file), 0o600);
        let bytes = std::fs::read(&file).unwrap();
        let alias = dir.join("alias");
        symlink(&cache, &alias).unwrap();
        assert!(!private_cache_dir(&alias));
        assert!(!private_cache_dir(&alias.join("nested")));
        assert!(!cache.join("nested").exists());
        assert!(!private_cache_dir(Path::new("relative")));
        let engine = new_engine().unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_cache_entry(&engine, &file).is_none());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let other = dir.join("other");
        std::fs::hard_link(&file, &other).unwrap();
        assert!(read_cache_entry(&engine, &file).is_none());
        std::fs::remove_file(&file).unwrap();
        symlink(&other, &file).unwrap();
        assert!(read_cache_entry(&engine, &file).is_none());
        assert_eq!(run(&dir, &cache).status, VerdictStatus::Pass);
        assert_eq!(std::fs::read(&other).unwrap(), bytes);
        assert!(!file.is_symlink());
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!private_cache_dir(&cache));
        assert!(!private_cache_dir(&cache.join("subdir")));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(run(&dir, &cache).status, VerdictStatus::Pass);
        assert!(!file.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn warm_run_loads_the_cached_module_instead_of_recompiling() {
        let dir = scratch("warm");
        let cache = scratch("warm_cache");
        let wat = wat_emitting(PASS_OUT);
        std::fs::write(dir.join("b.wat"), &wat).unwrap();

        assert_eq!(run(&dir, &cache).status, VerdictStatus::Pass);
        let entry = only_entry(&cache);
        assert_eq!(run(&dir, &cache).status, VerdictStatus::Pass);
        assert_eq!(only_entry(&cache), entry, "same key, no second entry");

        // Replace the entry with a *valid* entry of a different module: if the next run
        // reflects that module, the run came from the cache and not from the source.
        let engine = new_engine().unwrap();
        let other = Module::new(&engine, wat_emitting(FAIL_OUT)).unwrap();
        std::fs::write(&entry, entry_bytes(&other.serialize().unwrap())).unwrap();
        let v = run(&dir, &cache);
        assert_eq!(v.status, VerdictStatus::Fail, "{v:#?}");
    }

    #[test]
    fn corrupted_cache_entries_fall_back_to_recompiling_and_are_repaired() {
        let dir = scratch("corrupt");
        let cache = scratch("corrupt_cache");
        std::fs::write(dir.join("b.wat"), wat_emitting(PASS_OUT)).unwrap();
        assert_eq!(run(&dir, &cache).status, VerdictStatus::Pass);
        let entry = only_entry(&cache);
        let good = std::fs::read(&entry).unwrap();
        let engine = new_engine().unwrap();
        assert!(read_cache_entry(&engine, &entry).is_some());

        let mut flipped = good.clone();
        let mid = good.len() / 2;
        flipped[mid] ^= 0xff;
        let garbage_payload = b"\x7fELF-not-a-module".to_vec();
        let corruptions: Vec<(&str, Vec<u8>)> = vec![
            ("flipped payload byte", flipped),
            ("truncated", good[..good.len() / 2].to_vec()),
            ("header only", good[..6].to_vec()),
            ("empty", Vec::new()),
            ("garbage", b"not a cache entry at all".to_vec()),
            ("wrong magic", {
                let mut v = good.clone();
                v[0] = b'X';
                v
            }),
            // Internally consistent (digest matches) but not a wasmtime artifact.
            ("valid digest over garbage", entry_bytes(&garbage_payload)),
        ];
        for (label, bytes) in corruptions {
            std::fs::write(&entry, &bytes).unwrap();
            let v = run(&dir, &cache);
            assert_eq!(v.status, VerdictStatus::Pass, "{label}: {v:#?}");
            assert!(
                read_cache_entry(&engine, &entry).is_some(),
                "{label}: the entry must be rewritten with a valid artifact"
            );
        }
    }

    #[test]
    fn unusable_cache_directory_never_fails_the_run() {
        let dir = scratch("nocache");
        std::fs::write(dir.join("b.wat"), wat_emitting(PASS_OUT)).unwrap();
        // The "directory" is a regular file: it can neither be read from nor created.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        assert_eq!(run(&dir, &blocker).status, VerdictStatus::Pass);
        assert_eq!(run(&dir, &blocker.join("sub")).status, VerdictStatus::Pass);
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn apple_silicon_engine_is_interpreted() {
        assert!(new_engine().unwrap().is_pulley());
    }

    #[test]
    fn cache_key_depends_on_module_bytes() {
        let engine = new_engine().unwrap();
        assert_eq!(cache_key(&engine, b"a"), cache_key(&engine, b"a"));
        assert_ne!(cache_key(&engine, b"a"), cache_key(&engine, b"b"));
    }

    #[test]
    fn truncate_stderr_leaves_short_input_untouched() {
        assert_eq!(truncate_stderr("  boom \n"), "boom");
    }

    #[test]
    fn truncate_stderr_does_not_split_multibyte_char_at_limit() {
        // 'é' is 2 bytes: with a 1-byte prefix the limit (1024) falls inside a char.
        let s = format!("x{}", "é".repeat(STDERR_EXCERPT_LIMIT));
        assert!(!s.is_char_boundary(STDERR_EXCERPT_LIMIT));
        let out = truncate_stderr(&s);
        let body = out.strip_suffix("... (truncated)").expect("truncated");
        assert!(body.len() <= STDERR_EXCERPT_LIMIT);
        assert_eq!(body.len(), STDERR_EXCERPT_LIMIT - 1);
        assert!(body.starts_with('x') && body.ends_with('é'));
    }

    #[test]
    fn truncate_stderr_handles_four_byte_emoji_straddling_limit() {
        for pad in 0..4 {
            let s = format!(
                "{}{}",
                "a".repeat(STDERR_EXCERPT_LIMIT - pad),
                "🦀".repeat(8)
            );
            let out = truncate_stderr(&s);
            let body = out.strip_suffix("... (truncated)").expect("truncated");
            assert!(body.len() <= STDERR_EXCERPT_LIMIT, "pad={pad}");
            assert!(body.chars().all(|c| c == 'a' || c == '🦀'), "pad={pad}");
        }
    }

    #[test]
    fn excerpt_line_is_bounded_and_char_safe() {
        let long = "ñ".repeat(OUTPUT_LINE_EXCERPT_CHARS * 3);
        let out = excerpt_line(&long);
        assert_eq!(
            out.chars().filter(|c| *c == 'ñ').count(),
            OUTPUT_LINE_EXCERPT_CHARS
        );
        assert!(out.ends_with("... (truncated)"));
        assert_eq!(excerpt_line("short"), "short");
    }

    #[test]
    fn wasm_entry_path_escape_is_rejected() {
        let parent = scratch("escape_parent");
        let dir = parent.join("backend");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = parent.join("outside.wat");
        std::fs::write(&outside, wat_emitting(PASS_OUT)).unwrap();

        for entry in [
            "../outside.wat".to_string(),
            outside.to_string_lossy().into_owned(),
        ] {
            let mut m = manifest();
            m.execution = BackendExecution::Programmatic { entry };
            let v = run_wasm_backend_with(
                &dir,
                &m,
                &input(),
                L2Tier::Empirical,
                &WasmRunOptions::default(),
            );
            assert_eq!(v.status, VerdictStatus::Error, "{v:#?}");
            let err = v.error.expect("error detail");
            assert_eq!(err.kind, ErrorKind::Crash);
            assert!(
                err.stderr_excerpt.contains("must be relative")
                    || err.stderr_excerpt.contains("escapes Back-end directory"),
                "unexpected error: {}",
                err.stderr_excerpt
            );
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, dir.join("link.wat")).unwrap();
            let mut m = manifest();
            m.execution = BackendExecution::Programmatic {
                entry: "link.wat".into(),
            };
            let v = run_wasm_backend_with(
                &dir,
                &m,
                &input(),
                L2Tier::Empirical,
                &WasmRunOptions::default(),
            );
            assert_eq!(v.status, VerdictStatus::Error, "{v:#?}");
            let err = v.error.expect("error detail");
            assert!(
                err.stderr_excerpt.contains("escapes Back-end directory"),
                "unexpected error: {}",
                err.stderr_excerpt
            );
        }
    }
}
