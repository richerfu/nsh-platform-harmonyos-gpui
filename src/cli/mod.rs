mod module_meta;
mod nshm;
mod paths;
mod project;
mod runner;
mod sdk;
mod sign;
mod test;
mod tools;
mod typedefs;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail, ensure};
use clap::{Parser, ValueEnum};

const TARGET: &str = "harmonyos-gpui";

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Action {
    /// Generate a DevEco project and build its HAP when the tools are installed.
    Package,
    /// Build, install and launch on an hdc device.
    Run,
    /// Run a TSX app with hot reload through hdc rport.
    Dev,
    /// Run NSH tests on the device with the GPUI test agent.
    Test,
    /// Regenerate the N-API declarations in a platform checkout.
    Typedefs,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Runtime {
    Harmonyos,
    Openharmony,
}

#[derive(Parser, Debug)]
#[command(version, about = "Native Shell on HarmonyOS with GPUI Fast")]
struct Options {
    #[arg(value_enum)]
    action: Action,
    /// NSH project directory or entry file.
    #[arg(default_value = ".")]
    app: PathBuf,
    #[arg(short, long)]
    out: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "harmonyos")]
    runtime_os: Runtime,
    /// Minimum SDK API level (20, 23, 26).
    #[arg(long, value_parser = sdk::ApiLevel::parse, default_value = "26")]
    api: sdk::ApiLevel,
    /// Native architecture (arm64, armv7a, x86_64).
    #[arg(long, value_parser = sdk::Arch::parse)]
    arch: Option<sdk::Arch>,
    /// hdc target ID.
    #[arg(long)]
    device: Option<String>,
    /// Port to forward to the development server.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// Optimize native code (the default for package).
    #[arg(long, conflicts_with = "debug")]
    release: bool,
    /// Build an unoptimized runner (the default for run and dev).
    #[arg(long)]
    debug: bool,
    /// Generate the complete DevEco project without running hvigor.
    #[arg(long)]
    no_hap: bool,
    /// Use NativeVSync instead of XComponent frame callbacks.
    #[arg(long)]
    native_vsync: bool,
    /// Run tests matching any of the supplied filters.
    #[arg(long = "filter", value_name = "NAME")]
    filters: Vec<String>,
    /// Stop after N failures across test files (default 1).
    #[arg(long, num_args = 0..=1, default_missing_value = "1", value_name = "N")]
    bail: Option<std::num::NonZeroUsize>,
    /// Retry each failed test up to N times.
    #[arg(long, value_name = "N")]
    retry: Option<u32>,
    /// Write the device test results as JUnit XML.
    #[arg(long)]
    junit: Option<PathBuf>,
    /// Print device test traces.
    #[arg(long)]
    trace: bool,
    #[arg(short, long)]
    verbose: bool,
}

impl Options {
    fn is_release(&self) -> bool {
        self.release || (self.action == Action::Package && !self.debug)
    }
}

pub(super) fn main() -> Result<()> {
    let opts = Options::parse();
    let packaging = opts.action == Action::Package;
    ensure!(
        packaging || !opts.no_hap,
        "--no-hap is only valid for package"
    );
    ensure!(
        opts.port.is_none() || opts.action == Action::Dev,
        "--port is only valid for dev"
    );
    ensure!(
        opts.action == Action::Test
            || (opts.filters.is_empty()
                && opts.bail.is_none()
                && opts.retry.is_none()
                && opts.junit.is_none()
                && !opts.trace),
        "--filter, --bail, --retry, --junit and --trace are only valid for test"
    );
    if opts.action == Action::Typedefs {
        return typedefs::generate(&opts.app);
    }
    let plan = (opts.action == Action::Test)
        .then(|| test::Plan::read(&opts.app))
        .transpose()?;
    let release = opts.is_release();
    let entry = plan
        .as_ref()
        .map_or(&opts.app, |p| &p.app)
        .canonicalize()
        .with_context(|| format!("opening {}", opts.app.display()))?;
    let app = if entry.is_file() {
        entry.parent().unwrap()
    } else {
        &entry
    };
    let mut config = project::Config::read(app)?;
    let dev_port = if matches!(opts.action, Action::Dev | Action::Test) {
        ensure!(
            plan.is_some() || !config.rust(),
            "A Rust root has no TSX bundle to reload. Use nsh run --target {TARGET}"
        );
        Some(opts.port.unwrap_or_else(tools::free_dev_port))
    } else {
        None
    };
    let work = app.join(".nsh").join(TARGET);
    let out = opts.out.clone().unwrap_or_else(|| {
        if packaging {
            app.join(".nsh/out").join(TARGET)
        } else {
            work.join("project")
        }
    });
    let tools = sdk::DevEco::find();
    let ndk = sdk::Ndk::find()?;
    ndk.check_api(opts.api)?;
    let arch = opts
        .arch
        .or_else(|| {
            if packaging {
                None
            } else {
                sdk::device_arch(
                    tools.as_ref().and_then(|t| t.sdk.as_deref()),
                    opts.device.as_deref(),
                )
            }
        })
        .unwrap_or_default();
    let build = work.join("build");
    clear_generated(&build)?;
    let mut nsh = Command::new(env::var_os("NSH").unwrap_or_else(|| "nsh".into()));
    nsh.arg("build").arg(&entry).arg("--out").arg(&build);
    if release {
        nsh.arg("--release");
    }
    checked(&mut nsh, "nsh build")?;
    let runner = work.join("runner");
    runner::write(&runner, app, arch, &mut config, &opts)?;
    let library = runner::build(&runner, &ndk, arch, release, opts.verbose)?;
    let signed = project::generate(&out, &config, &build, dev_port, &opts, &ndk, arch, &library)?;
    println!("DevEco project: {}", out.display());
    if opts.no_hap {
        return Ok(());
    }
    let Some(tools) = tools else {
        if packaging {
            println!(
                "Build the project in DevEco Studio or set DEVECO_STUDIO_HOME to build a HAP."
            );
            return Ok(());
        }
        bail!("To run the app, set DEVECO_STUDIO_HOME to an installation with hvigor and ohpm");
    };
    let hap = tools::hap(&tools, &out, &config.id, signed, &opts, release)?;
    println!("HAP: {}", hap.display());
    if !packaging {
        ensure!(
            signed != project::Signing::Unsigned || opts.runtime_os == Runtime::Openharmony,
            "Cannot install an unsigned HAP on HarmonyOS ({}). Open {} in DevEco Studio, configure Signing Configs for product \"default\", and re-run.",
            hap.display(),
            out.display()
        );
        let device = tools::Device::install(&tools, opts.device.as_deref(), &hap)?;
        if let Some(plan) = plan {
            return plan.run(&opts, device, &config);
        }
        tools::run(&device, &entry, &config.id, dev_port, release)?;
    }
    Ok(())
}

fn checked(command: &mut Command, name: &str) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("running {name}"))?;
    ensure!(status.success(), "{name} failed with {status}");
    Ok(())
}

// Only called on directories owned by the generator.
fn clear_generated(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
