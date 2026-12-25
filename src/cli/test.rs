//! Run each test app in a fresh GPUI session on the selected device.
mod report;

use super::{
    Options, TARGET,
    paths::join_all,
    project::Config,
    tools::{Device, Forward},
};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use nsh_dev::{AppInfo, ClientEvent, DevServer, protocol::TestStep};
use nsh_testing::{BailCounter, Host, HostOptions, HostTarget, Platform, StartHost, TestRun};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, IsTerminal as _, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

impl Plan {
    pub(super) fn run(
        &self,
        options: &Options,
        device: Device,
        config: &Config,
        port: u16,
    ) -> Result<()> {
        fs::create_dir_all(self.work.join("artifacts"))?;
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.work.join("run.lock"))?;
        lock.try_lock()
            .context("another device test is running for this app")?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = cancelled.clone();
        ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
        let desktop = device.desktop()?;
        let hosts = Arc::new(Hosts {
            app: self.app.clone(),
            work: self.work.clone(),
            bundle: config.id.clone(),
            device,
            port,
            desktop,
            rust_root: config.rust(),
            verbose: options.verbose,
            built: Mutex::default(),
            active: AtomicBool::new(false),
            cancelled: cancelled.clone(),
        });
        let sessions = hosts.clone();
        let starter: StartHost = Arc::new(move |entry, options| {
            sessions
                .start(entry, options)
                .map(|host| Box::new(host) as Box<dyn Host>)
                .map_err(|e| format!("{e:#}"))
        });
        let sets = vec![nsh_base::registry()];
        let mut target = HostTarget::default();
        target.name = TARGET.into();
        target.platform = if desktop {
            Platform::Linux
        } else {
            Platform::Android
        };
        target.sized = desktop;
        let run = TestRun {
            ui_sets: sets.clone(),
            compile: nsh_testing::compiler(sets),
            work_dir: self.work.join("files"),
            filters: options.filters.clone(),
            only_tests: None,
            bail: options.bail.map(|count| count.get()),
            retry: options.retry.unwrap_or_default(),
            trace: options
                .trace
                .then(|| Arc::new(Mutex::new(Box::new(io::stdout()) as _))),
            host: Some(starter),
            target: Some(target),
            page_host: None,
        };
        let start = Instant::now();
        let mut report = report::Report::default();
        let failures = run.bail.map(|limit| BailCounter::new(limit, 0));
        for file in &self.files {
            if failures.as_ref().is_some_and(BailCounter::is_reached) {
                break;
            }
            let _ = fs::remove_file(join_all(&self.work, ["artifacts", "last.png"]));
            if cancelled.load(Ordering::Acquire) {
                report.error(file, "test run interrupted");
                break;
            }
            let mut record =
                |result: &nsh_testing::TestResult| report.record(file, result, &self.work);
            let outcome = match &failures {
                Some(counter) => counter.run_file(&run, file, &mut record),
                None => nsh_testing::run_file(&run, file, &mut record),
            };
            if let Err(error) = outcome {
                if let Some(counter) = &failures {
                    counter.record_failure();
                }
                report.error(file, &error);
            }
        }
        cancelled.store(true, Ordering::Release);
        hosts.device.stop(&hosts.bundle);
        if let Some(path) = &options.junit {
            report.write(path, start.elapsed())?;
        }
        report.finish(start.elapsed())
    }
}

struct Hosts {
    app: PathBuf,
    work: PathBuf,
    device: Device,
    port: u16,
    desktop: bool,
    bundle: String,
    rust_root: bool,
    verbose: bool,
    active: AtomicBool,
    cancelled: Arc<AtomicBool>,
    built: Mutex<BTreeMap<PathBuf, Arc<Build>>>,
}

struct Session {
    hosts: Arc<Hosts>,
    server: DevServer,
    forward: Option<Forward>,
    closed: AtomicBool,
}

impl Host for Session {
    fn step(&self, step: TestStep, timeout: Duration) -> Result<serde_json::Value, String> {
        let quit = matches!(step, TestStep::Quit);
        let capture = !matches!(
            step,
            TestStep::Screenshot | TestStep::WindowScreenshot { .. }
        );
        let result = self.server.step(step, timeout);
        if quit {
            self.closed.store(result.is_ok(), Ordering::Release);
        } else if result.is_err()
            && capture
            && let Ok(shot) = self
                .server
                .step(TestStep::Screenshot, Duration::from_secs(3))
            && let Some(encoded) = shot.as_str()
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded)
        {
            let _ = fs::write(self.hosts.work.join("artifacts/last.png"), bytes);
        }
        result
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Acquire) && self.server.has_tester() {
            let _ = self.server.step(TestStep::Quit, Duration::from_secs(5));
        }
        self.hosts.device.stop(&self.hosts.bundle);
        self.forward.take();
        self.hosts.active.store(false, Ordering::Release);
    }
}

impl Hosts {
    fn start(self: &Arc<Self>, entry: &Path, options: &HostOptions) -> Result<Session> {
        let server = self.serve(entry, options)?;
        ensure!(
            !self.active.swap(true, Ordering::AcqRel),
            "close the previous test app before opening another"
        );
        let mut session = Session {
            hosts: self.clone(),
            server,
            forward: None,
            closed: AtomicBool::new(false),
        };
        session.forward = Some(
            self.device
                .forward(self.port, session.server.local_addr().port())?,
        );
        self.device.stop(&self.bundle);
        self.device.start(&self.bundle)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !session.server.has_tester() {
            ensure!(
                !self.cancelled.load(Ordering::Acquire),
                "test run interrupted"
            );
            ensure!(
                Instant::now() < deadline,
                "the GPUI test agent did not connect in 30 seconds"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(session)
    }

    fn serve(&self, entry: &Path, options: &HostOptions) -> anyhow::Result<DevServer> {
        let trace = options.trace.clone();
        let verbose = self.verbose;
        // nsh build is an external compiler. Ask DevClient to negotiate source,
        // so its QuickJS bytecode version never has to match this runner's.
        let server = DevServer::start(
            "127.0.0.1:0".parse()?,
            "",
            Some(self.app.clone()),
            move |event| match event {
                ClientEvent::Trace { items } => {
                    if let Some(trace) = &trace {
                        trace(items);
                    }
                }
                ClientEvent::Log(log)
                    if verbose || log.level == nsh_dev::protocol::LogLevel::Error =>
                {
                    eprintln!("{}: {}", log.target, log.message);
                }
                _ => {}
            },
        )
        .map_err(anyhow::Error::msg)?;
        server.test_session();
        server.set_test_storage(options.storage.clone());
        server.set_test_trace(options.trace.is_some());
        server.set_test_environment(options.environment.clone());
        if let Some(network) = &options.network {
            server.set_test_network(network.clone());
        }
        let canonical = entry.canonicalize()?;
        let root =
            self.rust_root && (canonical == self.app || canonical == self.app.join("nsh.json"));
        let built = self.build(&canonical, root)?;
        server.serve_files(built.assets.clone());
        if root {
            server.publish_root();
        } else {
            let window = if self.desktop
                && let Some(size) = options.size
            {
                Some(apply_test_window_size(built.window.as_deref(), size))
            } else {
                built.window.clone()
            };
            server.publish(
                Vec::new(),
                built.source.clone(),
                built.map.clone(),
                AppInfo {
                    capabilities: built.capabilities.clone(),
                    id: built.id.clone(),
                    url_schemes: built.url_schemes.clone(),
                    window,
                    application: built.application.clone(),
                    extensions: Vec::new(),
                },
                None,
                built.ui_sets.clone(),
            );
        }
        Ok(server)
    }

    fn build(&self, entry: &Path, root: bool) -> anyhow::Result<Arc<Build>> {
        let mut cache = self.built.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(built) = cache.get(entry) {
            return Ok(built.clone());
        }
        let out = self.work.join("bundles").join(cache.len().to_string());
        let mut command = Command::new(std::env::var_os("NSH").unwrap_or_else(|| "nsh".into()));
        command.arg("build").arg(entry).arg("--out").arg(&out);
        if !self.verbose {
            command.stdout(std::process::Stdio::null());
        }
        if !command
            .status()
            .context("building the app with nsh")?
            .success()
        {
            bail!("nsh build failed for {}", entry.display());
        }
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("app.json"))?)?;
        let ui_sets = metadata["uiSets"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_else(|| vec!["nsh/base".into()]);
        let url_schemes = nsh_core::url_scheme::AppLinks::from_json(&metadata)
            .schemes()
            .to_vec();
        let built = Arc::new(Build {
            source: if root {
                String::new()
            } else {
                std::fs::read_to_string(out.join("bundle.js"))?
            },
            map: Build::optional_text(&out.join("bundle.js.map"))?,
            capabilities: Build::optional_text(&out.join("capabilities.json"))?,
            id: metadata["id"].as_str().map(str::to_owned),
            url_schemes,
            window: metadata.get("window").map(ToString::to_string),
            application: metadata.get("application").map(ToString::to_string),
            ui_sets,
            assets: Assets::collect(&out.join("assets"))?,
        });
        cache.insert(entry.to_path_buf(), built.clone());
        Ok(built)
    }
}

struct Build {
    source: String,
    map: Option<String>,
    capabilities: Option<String>,
    id: Option<String>,
    url_schemes: Vec<String>,
    window: Option<String>,
    application: Option<String>,
    ui_sets: Vec<String>,
    assets: Vec<(String, PathBuf)>,
}

struct Assets;
impl Assets {
    fn collect(root: &Path) -> anyhow::Result<Vec<(String, PathBuf)>> {
        let mut files = Vec::new();
        if root.is_dir() {
            Self::walk(root, root, &mut files)?;
        }
        Ok(files)
    }
    fn walk(root: &Path, directory: &Path, out: &mut Vec<(String, PathBuf)>) -> anyhow::Result<()> {
        let mut entries = std::fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let kind = entry.file_type()?;
            if kind.is_dir() {
                Self::walk(root, &entry.path(), out)?;
            } else if kind.is_file() {
                out.push((
                    artifact_path(entry.path().strip_prefix(root)?)?,
                    entry.path(),
                ));
            }
        }
        Ok(())
    }
}

fn artifact_path(path: &Path) -> anyhow::Result<String> {
    path.components()
        .map(|part| match part {
            Component::Normal(name) => name
                .to_str()
                .map(str::to_owned)
                .context("asset paths must be UTF-8"),
            _ => bail!("asset path must stay inside assets/"),
        })
        .collect::<anyhow::Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

impl Build {
    fn optional_text(path: &Path) -> anyhow::Result<Option<String>> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

fn apply_test_window_size(
    existing: Option<&str>,
    size: nsh_core::geometry::Size<nsh_core::geometry::Points>,
) -> String {
    let mut map = existing
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    map.insert(
        "defaultSize".into(),
        serde_json::json!({
            "width": size.width.0,
            "height": size.height.0,
        }),
    );
    map.entry("defaultPosition".to_owned())
        .or_insert_with(|| serde_json::Value::String("center".into()));
    serde_json::Value::Object(map).to_string()
}

pub(super) struct Plan {
    pub(super) app: PathBuf,
    work: PathBuf,
    files: Vec<PathBuf>,
}
impl Plan {
    pub(super) fn read(given: &Path) -> anyhow::Result<Self> {
        let path = given
            .canonicalize()
            .with_context(|| format!("no test input {}", given.display()))?;
        let directory = if path.is_dir() {
            path.as_path()
        } else {
            path.parent().context("test file has no parent")?
        };
        let app = directory
            .ancestors()
            .find(|dir| dir.join("nsh.json").is_file())
            .context("test input is not inside an NSH app (no nsh.json)")?
            .to_path_buf();
        let work = join_all(&app, [".nsh", TARGET, "test"]);
        let mut files = Vec::new();
        if path.is_dir() {
            Self::discover(&path, &mut files)?;
        } else if is_test(&path) {
            files.push(path.clone());
        } else {
            let mut steps = String::new();
            let stdin = io::stdin();
            if !stdin.is_terminal() {
                stdin.lock().read_to_string(&mut steps)?;
            }
            let files_dir = work.join("files");
            fs::create_dir_all(&files_dir)?;
            let file = files_dir.join(format!("steps-{}.test.ts", std::process::id()));
            let entry =
                serde_json::to_string(path.to_str().context("test entry path must be UTF-8")?)?;
            fs::write(
                &file,
                format!(
                    "import {{ test, open, expect }} from 'nsh/test';\ntest('steps', async () => {{\nconst app = await open({entry}, {{ network: 'live' }});\nawait app.wait(500);\n{steps}\n}});\n"
                ),
            )?;
            files.push(file);
        }
        files.sort();
        if files.is_empty() {
            bail!("no *.test.tsx or *.test.ts files in {}", path.display());
        }
        Ok(Self { app, work, files })
    }
    fn discover(directory: &Path, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
        let mut entries = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if ![
                    ".nsh",
                    ".git",
                    "node_modules",
                    "oh_modules",
                    "target",
                    "build",
                ]
                .iter()
                .any(|skip| entry.file_name() == *skip)
                {
                    Self::discover(&entry.path(), files)?;
                }
            } else if kind.is_file() && is_test(&entry.path()) {
                files.push(entry.path());
            }
        }
        Ok(())
    }
}

fn is_test(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.ends_with(".test.tsx") || s.ends_with(".test.ts"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn device_test_options_match_nsh() {
        let parse =
            |args: &[&str]| Options::try_parse_from(["platform", "test"].iter().chain(args));
        let opts = parse(&[
            "--filter", "video", "--filter", "window", "--bail", "--retry", "2",
        ])
        .unwrap();
        assert_eq!(opts.filters, ["video", "window"]);
        assert_eq!(opts.bail.unwrap().get(), 1);
        assert_eq!(opts.retry, Some(2));
        assert_eq!(parse(&["--bail=3"]).unwrap().bail.unwrap().get(), 3);
        assert!(parse(&["--bail", "0"]).is_err());
        assert!(parse(&["--retry", "-1"]).is_err());
    }

    #[test]
    fn nested_test_files_resolve_their_app_and_generated_files_are_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_owned();
        fs::create_dir_all(root.join("tests")).unwrap();
        fs::create_dir_all(root.join(".nsh")).unwrap();
        fs::write(root.join("nsh.json"), "{}").unwrap();
        let test_file = join_all(&root, ["tests", "a.test.tsx"]);
        fs::write(&test_file, "").unwrap();
        fs::write(join_all(&root, [".nsh", "old.test.tsx"]), "").unwrap();
        let plan = Plan::read(&root).unwrap();
        assert_eq!(plan.files, [test_file.canonicalize().unwrap()]);
        assert_eq!(
            Plan::read(&test_file).unwrap().app,
            root.canonicalize().unwrap()
        );
    }
}
