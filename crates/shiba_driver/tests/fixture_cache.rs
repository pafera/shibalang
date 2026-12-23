//! `SHIBA_FIXTURE_CACHE=1` skips a run fixture whose backend input and
//! downstream are what they were the last time it passed.
//!
//! The key is the fixture's text, what the driver's [`Gate`] is asked with
//! (LLVM's module before its passes, else Cranelift's link inputs) and the
//! backend's identity: the sources of what runs after that point (the LLVM
//! backend, the linker driver, this harness), the runtime archive, LLVM's
//! version, `cc --version`, the `SHIBA_*` environment and, for wasm, node and
//! wasi-sdk. A key it cannot compute runs the fixture. A pass is kept at
//! `target/shiba-fixture-cache/<backend>/<stem>`, or under
//! `SHIBA_FIXTURE_CACHE_DIR`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

use sha2::{Digest, Sha256};
use shiba_driver::Gate;
use shiba_span::hex;

/// Where one backend's passes are kept, and what its downstream is.
#[derive(Clone)]
pub struct Cache {
    dir: PathBuf,
    identity: Vec<u8>,
}

/// One fixture's question to the cache, while it builds.
pub struct Probe {
    cache: Cache,
    stem: String,
    text: String,
    /// The key asked and whether it was a hit.
    asked: Arc<Mutex<Option<(String, bool)>>>,
}

impl Cache {
    fn new(dir: PathBuf, identity: Vec<u8>) -> Cache {
        Cache { dir, identity }
    }

    /// The cache `SHIBA_FIXTURE_CACHE=1` asks for, for `backend`; `None` when
    /// it is off, blessing or checking leaks, or the identity is unknown.
    pub fn from_env(backend: &str, wasm: bool) -> Option<Cache> {
        if !Cache::covers(backend, std::env::var_os("SHIBA_FIXTURE_CACHE")) {
            return None;
        }
        Cache::at(
            Cache::dir_from(|name| std::env::var_os(name))?,
            backend,
            wasm,
        )
    }

    /// `SHIBA_FIXTURE_CACHE=gate` (`ci.sh gate`) never skips a debug fixture: its
    /// unchanged rebuild depends on the front end, which the key does not hold.
    fn covers(backend: &str, mode: Option<std::ffi::OsString>) -> bool {
        backend != "debug" || mode.is_none_or(|mode| mode != "gate")
    }

    /// Where [`Cache::from_env`] keeps passes, given the environment `var`.
    pub fn dir_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
        let on = var("SHIBA_FIXTURE_CACHE").is_some_and(|value| value == "1" || value == "gate");
        if !on || var("SHIBA_BLESS").is_some() || var("SHIBA_LEAKS").is_some() {
            return None;
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        Some(
            var("SHIBA_FIXTURE_CACHE_DIR")
                .map_or_else(|| root.join("target/shiba-fixture-cache"), PathBuf::from),
        )
    }

    /// `backend`'s cache under `dir`, with the real identity.
    pub fn at(dir: PathBuf, backend: &str, wasm: bool) -> Option<Cache> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        Cache::from_sources(dir, backend, wasm, &root)
    }

    /// [`Cache::at`] with the [`SOURCES`] under `root`.
    pub fn from_sources(dir: PathBuf, backend: &str, wasm: bool, root: &Path) -> Option<Cache> {
        let mut identity = sources(root)?;
        identity.extend(identity_rest()?);
        identity.extend(backend.as_bytes());
        if wasm {
            identity.extend(wasm_identity()?);
        }
        Some(Cache::new(dir.join(backend), identity))
    }

    /// The identity with byte `at` flipped.
    pub fn flipped(&self, at: usize) -> Cache {
        let mut identity = self.identity.clone();
        identity[at] ^= 1;
        Cache::new(self.dir.clone(), identity)
    }

    pub fn probe(&self, fixture: &Path, text: &str) -> Probe {
        let stem = fixture.file_stem().expect("a stem").to_string_lossy();
        Probe {
            cache: self.clone(),
            stem: stem.into_owned(),
            text: text.to_string(),
            asked: Arc::default(),
        }
    }
}

impl Probe {
    /// The gate the build asks.
    pub fn gate(&self) -> Gate {
        let (cache, stem, text) = (self.cache.clone(), self.stem.clone(), self.text.clone());
        let asked = Arc::clone(&self.asked);
        Gate::new(move |input| {
            let mut hasher = Sha256::new();
            for part in [&cache.identity[..], text.as_bytes(), input] {
                hasher.update((part.len() as u64).to_le_bytes());
                hasher.update(part);
            }
            let key = hex(&hasher.finalize());
            let path = cache.dir.join(&stem);
            let hit = fs::read_to_string(path).is_ok_and(|kept| kept == key);
            *asked.lock().expect("the probe") = Some((key, hit));
            !hit
        })
    }

    /// Whether the build stopped on a kept pass.
    pub fn hit(&self) -> bool {
        self.asked
            .lock()
            .expect("the probe")
            .as_ref()
            .is_some_and(|(_, hit)| *hit)
    }

    /// Keep the pass of a build that was asked; one that was not is not keyed.
    pub fn passed(&self) {
        let Some((key, _)) = self.asked.lock().expect("the probe").clone() else {
            return;
        };
        let _ = fs::create_dir_all(&self.cache.dir);
        let path = self.cache.dir.join(&self.stem);
        let temp = path.with_extension(format!("tmp{}", std::process::id()));
        if fs::write(&temp, key).is_err() || fs::rename(&temp, &path).is_err() {
            let _ = fs::remove_file(&temp);
        }
    }
}

/// Every file under `path`, sorted, into `hasher`; `None` if one is unreadable.
fn hash_tree(hasher: &mut Sha256, path: &Path) -> Option<()> {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(path)
            .ok()?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()
            .ok()?;
        entries.sort();
        for entry in entries {
            hash_tree(hasher, &entry)?;
        }
        return Some(());
    }
    let bytes = fs::read(path).ok()?;
    hasher.update(path.file_name()?.as_encoded_bytes());
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    Some(())
}

fn command_output(program: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// The files holding what runs after the gate: the LLVM backend, the
/// driver (units, link, the unchanged rebuild), the linker, this harness, the fixtures' data and the toolchain.
pub const SOURCES: &[&str] = &[
    "crates/shiba_codegen_llvm/src",
    "crates/shiba_driver/src",
    "crates/shiba_link",
    "crates/shiba_driver/tests/main.rs",
    "crates/shiba_driver/tests/par",
    "crates/shiba_driver/tests/run.rs",
    "crates/shiba_driver/tests/fixture_cache.rs",
    "tests/run/include_data",
    "Cargo.lock",
    "rust-toolchain.toml",
];

/// The hash of [`SOURCES`] under `root`.
fn sources(root: &Path) -> Option<Vec<u8>> {
    let mut hasher = Sha256::new();
    for part in SOURCES {
        hasher.update(part.as_bytes());
        hash_tree(&mut hasher, &root.join(part))?;
    }
    Some(hasher.finalize().to_vec())
}

/// What every backend's runs share downstream of the key besides
/// [`SOURCES`], once a process.
fn identity_rest() -> Option<&'static Vec<u8>> {
    static IDENTITY: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            let mut hasher = Sha256::new();
            hash_tree(&mut hasher, &shiba_link::runtime_archive()?)?;
            hasher.update(format!("{:?}", shiba_codegen_llvm::version()).as_bytes());
            let (cc, _) = shiba_link::c_compiler();
            hasher.update(command_output(&cc, &["--version"])?);
            let mut vars: Vec<(String, String)> = std::env::vars()
                .filter(|(name, _)| name.starts_with("SHIBA_") || name == "WASI_SDK_PATH")
                .filter(|(name, _)| {
                    ![
                        "SHIBA_FIXTURE",
                        "SHIBA_FIXTURE_CACHE",
                        "SHIBA_FIXTURE_CACHE_DIR",
                        "SHIBA_POOL_TIMES",
                        "SHIBA_THREADS",
                    ]
                    .contains(&name.as_str())
                })
                .collect();
            vars.sort();
            hasher.update(format!("{vars:?}").as_bytes());
            Some(hasher.finalize().to_vec())
        })
        .as_ref()
}

/// node's version and the wasm runtime archive.
fn wasm_identity() -> Option<&'static Vec<u8>> {
    static WASM: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    WASM.get_or_init(|| {
        let node = std::env::var("SHIBA_NODE").unwrap_or_else(|_| "node".to_string());
        let mut bytes = command_output(&node, &["--version"])?;
        let sdk = shiba_link::wasi_sdk()?;
        bytes.extend(sdk.to_string_lossy().as_bytes());
        let target = "wasm32-wasip1".parse().ok()?;
        let mut hasher = Sha256::new();
        hash_tree(&mut hasher, &shiba_link::cross_archive(&target)?)?;
        bytes.extend(hasher.finalize());
        Some(bytes)
    })
    .as_ref()
}

/// Each gate step keeps its passes apart, so a step's `SHIBA_*`
/// settings (verify, sanitize, no LLVM) do not evict another's.
#[test]
fn each_gate_step_keeps_its_own_passes() {
    if crate::pool::filtered() {
        return;
    }
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            (pairs.iter())
                .find(|(key, _)| *key == name)
                .map(|(_, value)| std::ffi::OsString::from(value))
        }
    };
    assert_eq!(Cache::dir_from(env(&[])), None);
    let on = Cache::dir_from(env(&[("SHIBA_FIXTURE_CACHE", "1")])).expect("on");
    assert!(on.ends_with("target/shiba-fixture-cache"), "{on:?}");
    const STEP: [(&str, &str); 2] = [
        ("SHIBA_FIXTURE_CACHE", "1"),
        ("SHIBA_FIXTURE_CACHE_DIR", "/gate/nextest"),
    ];
    assert_eq!(
        Cache::dir_from(env(&STEP)),
        Some(PathBuf::from("/gate/nextest"))
    );
    const GATE: [(&str, &str); 1] = [("SHIBA_FIXTURE_CACHE", "gate")];
    assert!(Cache::dir_from(env(&GATE)).is_some());
    for (backend, mode, covered) in [
        ("debug", "gate", false),
        ("llvm", "gate", true),
        ("lto", "gate", true),
        ("wasm", "gate", true),
        ("debug", "1", true),
    ] {
        assert_eq!(
            Cache::covers(backend, Some(mode.into())),
            covered,
            "{backend} {mode}"
        );
    }
    const BLESSING: [(&str, &str); 2] = [("SHIBA_FIXTURE_CACHE", "1"), ("SHIBA_BLESS", "1")];
    assert_eq!(Cache::dir_from(env(&BLESSING)), None);
}
