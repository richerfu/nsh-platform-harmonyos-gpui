//! Build, deploy and forward the NSH development server.

use crate::cli::{
    Options, Runtime, checked,
    project::Signing,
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
    signed: Signing,
    opts: &Options,
    release: bool,
) -> Result<PathBuf> {
    if signed == Signing::ConfigFile && tools.supports_sign_config_file() == Some(false) {
        bail!(
            "The selected hvigor cannot read {}. Set DEVECO_STUDIO_HOME to DevEco Studio 26.0.1 or newer (hvigor-ohos-plugin 6.26.22+).",
            out.join(".sign/sign-config.json5").display()
        );
    }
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
    if signed == Signing::ConfigFile
        && !signed_path.is_file()
        && outputs.join("entry-default-unsigned.hap").is_file()
    {
        bail!(
            "hvigor produced only an unsigned HAP. Check {} and the selected DevEco signing toolchain.",
            out.join(".sign/sign-config.json5").display()
        );
    }
    if signed != Signing::Unsigned {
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

    pub(super) fn start(&self, bundle: &str, dev_url: Option<&str>) -> Result<()> {
        let mut command = self.command();
        command.args(["shell", "aa", "start", "-a", "EntryAbility", "-b", bundle]);
        if let Some(url) = dev_url {
            command.args(["--ps", "nsh.devUrl", url]);
        }
        let text = self.execute(&mut command)?;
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

    fn clear_forward(&self, remote: &str, local: &str) {
        let _ = self.command().args(["fport", "rm", remote, local]).output();
        if let Ok(output) = self.command().args(["fport", "ls"]).output()
            && output.status.success()
        {
            let listing = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            for (stale_remote, stale_local) in parse_reverse_forwards_for_remote(&listing, remote) {
                let _ = self
                    .command()
                    .args(["fport", "rm", &stale_remote, &stale_local])
                    .output();
            }
        }
    }

    pub(super) fn forward(&self, device: u16, host: u16) -> Result<Forward> {
        let remote = format!("tcp:{device}");
        let local = format!("tcp:{host}");
        self.clear_forward(&remote, &local);
        let forward = self.execute(self.command().args(["rport", &remote, &local]))?;
        if !forward.contains("result:OK") && !forward.to_ascii_lowercase().contains("success") {
            bail!("Could not forward the development server: {forward}");
        }
        Ok(Forward(self.clone(), remote, local))
    }
}

fn parse_reverse_forwards_for_remote(fport_ls_output: &str, remote: &str) -> Vec<(String, String)> {
    let mut matches = Vec::new();
    for line in fport_ls_output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(rev_idx) = tokens.iter().position(|&token| token == "[Reverse]") else {
            continue;
        };
        if rev_idx < 2 {
            continue;
        }
        let line_remote = tokens[rev_idx - 2];
        let line_local = tokens[rev_idx - 1];
        if line_remote.starts_with("tcp:") && line_remote == remote {
            matches.push((line_remote.to_owned(), line_local.to_owned()));
        }
    }
    matches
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
        return target.start(bundle, None);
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
    let dev_url = format!("http://127.0.0.1:{port}");
    if let Err(error) = target.start(bundle, Some(&dev_url)) {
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

#[cfg(test)]
mod tests {
    use super::parse_reverse_forwards_for_remote;

    #[test]
    fn external_signing_with_incompatible_hvigor_fails_before_install() -> anyhow::Result<()> {
        use super::{DevEco, Options, Signing, hap, sdk};
        use clap::Parser;
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("hvigor");
        let plugin = dir.join("hvigor-ohos-plugin");
        std::fs::create_dir_all(&plugin)?;
        std::fs::write(plugin.join("package.json"), "{}")?;
        let tools = DevEco {
            hvigor: sdk::Hvigor::Wrapper(dir.join("bin/hvigorw")),
            ohpm: None,
            sdk: None,
            node: None,
            java_home: None,
        };
        let opts = Options::try_parse_from(["cli", "package", "--debug"])?;
        let error = hap(
            &tools,
            tmp.path(),
            "com.example.app",
            Signing::ConfigFile,
            &opts,
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(".sign/sign-config.json5"));
        assert!(error.contains("DEVECO_STUDIO_HOME"));
        assert!(error.contains("26.0.1"));
        Ok(())
    }

    #[test]
    fn parse_reverse_forwards_matches_only_reverse_rules_for_remote() {
        let output = "\
3QC0124B25000500    tcp:8790 tcp:8790    [Forward]\r\n\
3QC0124B25000500    tcp:8790 tcp:54321    [Reverse]\r\n\
3QC0124B25000500    tcp:8791 tcp:8790    [Reverse]\n\
3QC0124B25000500    localabstract:demo tcp:8790    [Reverse]\n\
127.0.0.1:5555\ttcp:8790 tcp:54322\t[Reverse]\n\
3QC0124B25000500    tcp:8790 localabstract:sock    [Reverse]\n\
";
        assert_eq!(
            parse_reverse_forwards_for_remote(output, "tcp:8790"),
            vec![
                ("tcp:8790".to_owned(), "tcp:54321".to_owned()),
                ("tcp:8790".to_owned(), "tcp:54322".to_owned()),
                ("tcp:8790".to_owned(), "localabstract:sock".to_owned()),
            ]
        );
    }

    #[test]
    fn parse_reverse_forwards_ignores_empty_and_malformed_lines() {
        let output = "\
[Empty]\n\
\n\
[Fail]Connect failed\n\
3QC0124B25000500    tcp:8790    [Reverse]\n\
tcp:8790    [Reverse]\n\
";
        assert!(parse_reverse_forwards_for_remote(output, "tcp:8790").is_empty());
        assert!(parse_reverse_forwards_for_remote("", "tcp:8790").is_empty());
    }
}
