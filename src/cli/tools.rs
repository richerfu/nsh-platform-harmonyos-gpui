//! Build, deploy and forward the NSH development server.

use crate::cli::{
    Options, Runtime, checked,
    sdk::{self, DevEco},
    sign,
};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

// Successful hvigor builds can produce thousands of lines of dependency warnings.
// Keep them available with --verbose and always show diagnostics on failure.
fn build_step(cmd: &mut Command, label: &str, verbose: bool) -> Result<()> {
    if verbose {
        return checked(cmd, label);
    }
    println!("Running {label}...");
    let output = cmd.output().with_context(|| format!("running {label}"))?;
    ensure!(
        output.status.success(),
        "{label} failed with {}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

pub(crate) fn hap(
    tools: &DevEco,
    out: &Path,
    id: &str,
    signed: bool,
    opts: &Options,
    release: bool,
) -> Result<PathBuf> {
    if let sdk::Hvigor::Script { .. } = tools.hvigor
        && let Some(base) = sdk::BaseSdk::find()
    {
        fs::write(
            out.join("local.properties"),
            format!(
                "sdk.dir={}\n",
                base.dir.display().to_string().replace('\\', "/")
            ),
        )?;
    }
    let ohpm = tools
        .ohpm
        .as_ref()
        .context("Install ohpm to resolve the Ability HAR packages")?;
    build_step(
        tools
            .command(ohpm)
            .args(["install", "--all"])
            .current_dir(out),
        "ohpm install",
        opts.verbose,
    )?;
    let mode = if release { "release" } else { "debug" };
    build_step(
        tools
            .hvigor()
            .args([
                "assembleHap",
                "--mode",
                "module",
                "-p",
                "product=default",
                "-p",
                &format!("buildMode={mode}"),
                "--no-daemon",
            ])
            .current_dir(out),
        "hvigor assembleHap",
        opts.verbose,
    )?;
    let outputs = out.join("entry/build/default/outputs/default");
    let signed_path = outputs.join("entry-default-signed.hap");
    if signed {
        ensure!(
            signed_path.is_file(),
            "No signed HAP in {}",
            outputs.display()
        );
        return Ok(signed_path);
    }
    let unsigned = outputs.join("entry-default-unsigned.hap");
    ensure!(unsigned.is_file(), "No HAP in {}", outputs.display());
    if opts.runtime_os == Runtime::Openharmony
        && let Some(lib) = sdk::signing_lib()
    {
        sign::sign(
            &lib,
            &out.join("build/signing"),
            id,
            &unsigned,
            &signed_path,
            opts.verbose,
        )?;
        return Ok(signed_path);
    }
    println!(
        "Configure Signing Configs in DevEco Studio to install on a device requiring a signed HAP."
    );
    Ok(unsigned)
}

pub(crate) fn free_dev_port() -> u16 {
    (8790..=8890)
        .find(|&p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
        .unwrap_or(8790)
}

#[derive(Clone)]
pub(super) struct Device {
    hdc: PathBuf,
    id: Option<String>,
}

impl Device {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.hdc);
        if let Some(id) = &self.id {
            command.args(["-t", id]);
        }
        command
    }

    fn execute(&self, command: &mut Command) -> Result<String> {
        let output = command.output().context("running hdc")?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        ensure!(
            output.status.success() && !text.contains("[Fail]") && !text.contains("error:"),
            "hdc failed: {text}"
        );
        Ok(text)
    }

    pub(super) fn install(tools: &DevEco, device: Option<&str>, hap: &Path) -> Result<Self> {
        let target = Device {
            hdc: tools.hdc().context("hdc not found")?,
            id: device.map(str::to_owned),
        };
        let install = target.execute(target.command().args(["install", "-r"]).arg(hap))?;
        ensure!(
            install.contains("install bundle successfully"),
            "hdc install failed: {install}"
        );
        Ok(target)
    }

    pub(super) fn start(&self, bundle: &str) -> Result<()> {
        let text = self.execute(self.command().args([
            "shell",
            "aa",
            "start",
            "-a",
            "EntryAbility",
            "-b",
            bundle,
        ]))?;
        ensure!(text.contains("success"), "Ability failed to start: {text}");
        Ok(())
    }

    pub(super) fn stop(&self, bundle: &str) {
        let _ = self
            .command()
            .args(["shell", "aa", "force-stop", bundle])
            .output();
    }

    pub(super) fn desktop(&self) -> Result<bool> {
        let kind = self.execute(self.command().args([
            "shell",
            "param",
            "get",
            "const.product.devicetype",
        ]))?;
        Ok(matches!(
            kind.trim().to_ascii_lowercase().as_str(),
            "2in1" | "pc" | "desktop"
        ))
    }

    pub(super) fn forward(&self, device: u16, host: u16) -> Result<Forward> {
        let remote = format!("tcp:{device}");
        let local = format!("tcp:{host}");
        let forward = self.execute(self.command().args(["rport", &remote, &local]))?;
        if !forward.contains("result:OK") && !forward.to_ascii_lowercase().contains("success") {
            bail!("Could not forward the development server: {forward}");
        }
        Ok(Forward(self.clone(), remote, local))
    }
}

// Remove only the reverse mapping created by this invocation.
pub(super) struct Forward(Device, String, String);
impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self
            .0
            .command()
            .args(["fport", "rm", &self.1, &self.2])
            .output();
    }
}

pub(crate) fn run(
    target: &Device,
    app: &Path,
    bundle: &str,
    port: Option<u16>,
    release: bool,
) -> Result<()> {
    let Some(port) = port else {
        return target.start(bundle);
    };
    let _forward = target.forward(port, port)?;
    let mut server = Command::new(env::var_os("NSH").unwrap_or_else(|| "nsh".into()));
    server
        .arg("dev")
        .arg(app)
        .args(["--server-only", "--port", &port.to_string()]);
    if release {
        server.arg("--release");
    }
    // The parent may receive a signal without the child (e.g. IDE stop).
    // Reap the server and drop the port guard on both paths.
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stopping);
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))?;
    let mut server = server.spawn().context("starting nsh dev --server-only")?;
    if let Err(error) = target.start(bundle) {
        let _ = server.kill();
        let _ = server.wait();
        return Err(error);
    }
    loop {
        if stopping.load(Ordering::Relaxed) {
            let _ = server.kill();
            server.wait()?;
            return Ok(());
        }
        if let Some(status) = server.try_wait()? {
            ensure!(status.success(), "nsh dev exited with {status}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
