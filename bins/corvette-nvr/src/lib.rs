//! Corvette NVR CLI entrypoint logic.

use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

mod analysis;
mod enrichments;
mod pipeline;
#[cfg(unix)]
mod profile;
mod recording;
#[cfg(unix)]
mod scaling;
use corvette_config::{
    CompositeSecretResolver, CorvetteConfig, EnvSecretResolver, FileSecretResolver,
    import_frigate_yaml,
};
use corvette_domain::HardwareTier;
use corvette_reqcheck::verify_workspace;

use corvette_runtime::{
    BackoffPolicy, RuntimeProfile, Supervisor, SupervisorConfig, init_tracing,
    probe_host_capabilities,
};
use tokio_util::sync::CancellationToken;

/// Executes the Corvette NVR CLI with the provided arguments and output streams.
pub fn run<I, W1, W2>(args: I, out: &mut W1, err: &mut W2) -> ExitCode
where
    I: IntoIterator<Item = String>,
    W1: Write,
    W2: Write,
{
    let argv: Vec<String> = args.into_iter().collect();
    match argv.first().map(String::as_str) {
        Some("version") => cmd_version(out),
        #[cfg(unix)]
        Some(cmd @ ("mobilenet-profile" | "mobilenet-operators")) => {
            use corvette_inference::legacy::SpatialLayout;
            let (root, layout) = match &argv[1..] {
                [root] => (root, SpatialLayout::Direct),
                [root, flag] if flag == "--coalesce" => (root, SpatialLayout::Coalesced),
                _ => return print_usage(err),
            };
            profile::run(
                Path::new(root),
                cmd == "mobilenet-operators",
                layout,
                out,
                err,
            )
        }
        #[cfg(unix)]
        Some("mobilenet-scaling") => {
            scaling::run(&argv[1..], out, err).unwrap_or_else(|| print_usage(err))
        }
        #[cfg(unix)]
        Some("model-check") => match &argv[1..] {
            [root] => match analysis::model_check(Path::new(root)) {
                Ok(report) => {
                    let _ = writeln!(out, "{report}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    let _ = writeln!(err, "Model check failed: {e}");
                    ExitCode::FAILURE
                }
            },
            _ => print_usage(err),
        },
        Some("motion-check") => {
            analysis::diagnostic(out);
            ExitCode::SUCCESS
        }
        Some("hardware-info") => cmd_hardware_info(out),
        Some("print-schema") => cmd_print_schema(out),
        Some("verify-requirements") => cmd_verify_requirements(&argv[1..], out, err),
        Some("validate-config") => cmd_validate_config(&argv[1..], out, err),
        Some("import-frigate-config") => cmd_import_frigate_config(&argv[1..], out, err),
        Some("init-admin" | "init-viewer") => cmd_provision(&argv, err),
        Some("serve") => cmd_serve(&argv[1..], out, err),
        _ => print_usage(err),
    }
}

fn cmd_version<W: Write>(out: &mut W) -> ExitCode {
    let _ = writeln!(out, "corvette-nvr {}", env!("CARGO_PKG_VERSION"));
    ExitCode::SUCCESS
}

fn cmd_hardware_info<W: Write>(out: &mut W) -> ExitCode {
    let caps = probe_host_capabilities();
    let tier = HardwareTier::classify(&caps);
    let profile = RuntimeProfile::for_tier(tier, caps.logical_cores);
    let _ = writeln!(
        out,
        "Hardware tier: {:?} (cores={}, ram_mib={}, avx2_or_neon={}, hw_accel={}, workers={}, eco_idle={})",
        tier,
        caps.logical_cores,
        caps.total_ram_mib,
        caps.has_avx2_or_neon,
        caps.has_hw_accelerator,
        profile.worker_threads,
        profile.default_eco_keyframe_idle
    );
    ExitCode::SUCCESS
}

fn cmd_print_schema<W: Write>(out: &mut W) -> ExitCode {
    let schema = CorvetteConfig::json_schema();
    if let Ok(pretty) = serde_json::to_string_pretty(&schema) {
        let _ = writeln!(out, "{pretty}");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_verify_requirements<W1: Write, W2: Write>(
    args: &[String],
    out: &mut W1,
    err: &mut W2,
) -> ExitCode {
    let req_dir = args
        .first()
        .map(String::as_str)
        .unwrap_or("docs/requirements");
    let root = args.get(1).map(String::as_str).unwrap_or(".");
    match verify_workspace(Path::new(req_dir), Path::new(root)) {
        Ok(report) => {
            let _ = writeln!(
                out,
                "Requirements verified: {} epics, {} requirements ({} tagged in tests)",
                report.total_epics,
                report.total_requirements,
                report.verified_requirements.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = writeln!(err, "Requirements verification failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn config_argument(args: &[String], command: &str, err: &mut impl Write) -> Option<String> {
    let Some(path) = args.first() else {
        let _ = writeln!(err, "Usage: corvette-nvr {command} <path>");
        return None;
    };
    corvette_config::read_config_text(path)
        .inspect_err(|e| {
            let _ = writeln!(err, "Failed to read '{path}': {e}");
        })
        .ok()
}

fn cmd_validate_config<W1: Write, W2: Write>(
    args: &[String],
    out: &mut W1,
    err: &mut W2,
) -> ExitCode {
    let Some(yaml) = config_argument(args, "validate-config", err) else {
        return ExitCode::FAILURE;
    };
    match CorvetteConfig::from_yaml_str(&yaml) {
        Ok(cfg) => {
            print_config_summary(&cfg, out);
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = writeln!(err, "Config validation failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_import_frigate_config<W1: Write, W2: Write>(
    args: &[String],
    out: &mut W1,
    err: &mut W2,
) -> ExitCode {
    let Some(yaml) = config_argument(args, "import-frigate-config", err) else {
        return ExitCode::FAILURE;
    };
    let tier = HardwareTier::classify(&probe_host_capabilities());
    match import_frigate_yaml(&yaml, tier) {
        Ok(report) => {
            print_config_summary(&report.config, out);
            for diag in &report.diagnostics {
                let _ = writeln!(
                    out,
                    "  [{:?}] {}: {}",
                    diag.severity, diag.path, diag.message
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = writeln!(err, "Frigate config import failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_config_summary<W: Write>(cfg: &CorvetteConfig, out: &mut W) {
    let _ = writeln!(
        out,
        "Config valid: {} cameras, {} profiles",
        cfg.cameras.len(),
        cfg.profiles.len()
    );
    for (name, cam) in &cfg.cameras {
        let urls: Vec<&str> = cam.streams.iter().map(|s| s.url.redacted()).collect();
        let _ = writeln!(out, "  - {name}: {}", urls.join(", "));
    }
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = term.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

fn config_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn cmd_provision<W: Write>(args: &[String], err: &mut W) -> ExitCode {
    use corvette_security::admin::{Verifier, ViewerName};
    let (config, viewer) = match args {
        [cmd, path] if cmd == "init-admin" => (path, None),
        [cmd, path, name] if cmd == "init-viewer" => {
            let Ok(viewer) = ViewerName::try_from(name.clone()) else {
                return print_usage(err);
            };
            (path, Some(viewer))
        }
        _ => return print_usage(err),
    };
    let path = Path::new(config);
    let stdin = std::io::stdin();
    if stdin.is_terminal() || !path.is_file() {
        let _ = writeln!(
            err,
            "Provide an existing configuration and pipe one password on stdin"
        );
        return ExitCode::FAILURE;
    }
    // 256 UTF-8 characters plus CRLF and one byte to detect overflow.
    let mut line = zeroize::Zeroizing::new(String::with_capacity(1027));
    let result = stdin
        .take(1027)
        .read_to_string(&mut line)
        .ok()
        .and_then(|_| {
            let raw = line
                .strip_suffix("\r\n")
                .or_else(|| line.strip_suffix('\n'))
                .unwrap_or(&line);
            let password = corvette_security::SecretValue::new(raw).ok()?;
            let tier = HardwareTier::classify(&probe_host_capabilities());
            Verifier::create(config_dir(path), viewer.as_ref(), &password, tier).ok()
        });
    if result.is_some() {
        return ExitCode::SUCCESS;
    }
    let _ = writeln!(
        err,
        "Cannot initialize account; require 15–256 characters on one line and no existing verifier"
    );
    ExitCode::FAILURE
}

fn cmd_serve<W1: Write, W2: Write>(args: &[String], out: &mut W1, err: &mut W2) -> ExitCode {
    let Some(path) = args.first() else {
        let _ = writeln!(err, "Usage: corvette-nvr serve <path>");
        return ExitCode::FAILURE;
    };
    let cancel = CancellationToken::new();
    let sig_cancel = cancel.clone();
    run_serve_with_cancel(Path::new(path), cancel, out, err, Some(sig_cancel))
}

// Separate reloadable settings from the immutable startup configuration.
fn serve_config(path: &Path) -> Result<(CorvetteConfig, bool), &'static str> {
    let yaml =
        corvette_config::read_config_text(path).map_err(|_| "Failed to read configuration")?;
    let resolver = CompositeSecretResolver::new(
        Some(FileSecretResolver::new("/run/secrets")),
        EnvSecretResolver,
    );
    // Parser diagnostics can contain expanded secrets.
    let mut config = CorvetteConfig::from_yaml_template(&yaml, &resolver)
        .map_err(|_| "Config validation or secret resolution failed")?
        .config;
    let enabled = std::mem::take(&mut config.face_recognition.enabled);
    Ok((config, enabled))
}

/// Validates config, sizes the Tokio runtime to the host tier, and runs the supervisor until cancelled.
pub fn run_serve_with_cancel<W1: Write, W2: Write>(
    config_path: &Path,
    cancel: CancellationToken,
    out: &mut W1,
    err: &mut W2,
    signal_hook: Option<CancellationToken>,
) -> ExitCode {
    let (core, enabled) = match serve_config(config_path) {
        Ok(config) => config,
        Err(reason) => {
            let _ = writeln!(err, "{reason}");
            return ExitCode::FAILURE;
        }
    };
    let base = config_dir(config_path);
    let mut weights = enrichments::Weights::default();
    if weights.apply(base, enabled).is_err() {
        let _ = writeln!(err, "Cannot load face weights");
        return ExitCode::FAILURE;
    }
    let caps = probe_host_capabilities();
    let tier = HardwareTier::classify(&caps);
    let profile = RuntimeProfile::for_tier(tier, caps.logical_cores);

    let mut worker = match pipeline::Cameras::prepare(&core, base, profile) {
        Ok(worker) => worker,
        Err(reason) => {
            let _ = writeln!(err, "Cannot start recording: {reason}");
            return ExitCode::FAILURE;
        }
    };

    init_tracing("info");
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(profile.worker_threads)
        .enable_all()
        .build()
    else {
        let _ = writeln!(err, "Failed to initialise Tokio runtime");
        return ExitCode::FAILURE;
    };

    let Ok(backoff) = BackoffPolicy::new(Duration::from_secs(1), Duration::from_secs(30), 2) else {
        return ExitCode::FAILURE;
    };

    let https = match core.https.clone() {
        Some(config) => match rt.block_on(corvette_api::Https::bind(
            base,
            config,
            worker.catalog.clone(),
        )) {
            Ok(transport) => Some(transport),
            Err(reason) => {
                let _ = writeln!(err, "Cannot start HTTPS: {reason}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let restream = match &core.restream {
        Some(config) => match rt.block_on(corvette_api::restream::Listener::bind(
            config.port.get(),
            worker.mounts.clone(),
        )) {
            Ok(listener) => Some(listener),
            Err(_) => {
                let _ = writeln!(err, "Cannot start loopback RTSP listener");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let authority = worker.authority.take();
    let hooks = worker.hooks();
    let (primary, secondary) = worker.split();
    let cameras = primary.ids();
    let extra = secondary.ids();
    let detect: Arc<dyn corvette_runtime::CameraWorker> = Arc::new(secondary);
    let policy = SupervisorConfig {
        backoff,
        shutdown_timeout: Duration::from_secs(5),
        max_restarts: None,
    };
    let supervisor = Supervisor::new(policy, cancel, Arc::new(primary), hooks);

    let summary = rt.block_on(async move {
        let mut listeners = tokio::task::JoinSet::new();
        if let Some(sig) = signal_hook {
            #[cfg(unix)]
            let reload = enrichments::Reload::install(config_path, core, weights)?;
            tokio::spawn(async move {
                #[cfg(unix)]
                tokio::select! {
                    _ = shutdown_signal() => (),
                    () = reload.watch() => tracing::error!("reload handler stopped"),
                }
                #[cfg(not(unix))]
                let _ = shutdown_signal().await;
                sig.cancel();
            });
        }
        if let Some(client) = authority {
            listeners.spawn(client.serve());
        }
        if let Some(listener) = restream {
            listeners.spawn(listener.serve());
        }
        if let Some(listener) = https {
            listeners.spawn(listener.serve());
        }
        let auxiliary = extra.into_iter().map(|id| (id, detect.clone()));
        let summary = supervisor.run_with_auxiliary(cameras, auxiliary).await;
        Ok::<_, std::io::Error>(summary)
    });

    rt.shutdown_background();
    let Ok(summary) = summary else {
        let _ = writeln!(err, "Failed to install reload signal handler");
        return ExitCode::FAILURE;
    };
    let _ = writeln!(
        out,
        "Supervisor stopped: {} cameras, {} restarts, timed_out={}",
        summary.cameras_started, summary.total_restarts, summary.timed_out
    );
    if summary.timed_out || summary.flushes_failed != 0 {
        let _ = writeln!(
            err,
            "Shutdown incomplete: {} failed flushes",
            summary.flushes_failed
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn print_usage<W: Write>(err: &mut W) -> ExitCode {
    let _ = writeln!(
        err,
        "Usage: corvette-nvr <version|hardware-info|motion-check|model-check <directory>|mobilenet-profile <directory> [--coalesce]|mobilenet-operators <directory> [--coalesce]|mobilenet-scaling <directory> <1-16> [--independent]|print-schema|verify-requirements [req_dir] [root]|validate-config <path>|import-frigate-config <path>|init-admin <path>|init-viewer <path> <username>|serve <path>>"
    );
    ExitCode::FAILURE
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::fs;

    // @REQ-SEC-009
    #[test]
    fn parser_contract_cli_refuses_truncation() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.yml");
        let mut yaml = String::from("cameras: {}\n#");
        yaml.push_str(&"x".repeat(corvette_config::MAX_CONFIG_BYTES - yaml.len()));
        fs::write(&path, &yaml)?;
        assert_eq!(corvette_config::read_config_text(&path)?, yaml);
        assert!(serve_config(&path).is_ok());
        yaml.push('x');
        fs::write(&path, yaml)?;
        assert_eq!(serve_config(&path), Err("Failed to read configuration"));
        for command in ["validate-config", "import-frigate-config"] {
            let mut err = Vec::new();
            let args = [command.to_owned(), path.display().to_string()];
            assert_eq!(run(args, &mut Vec::new(), &mut err), ExitCode::FAILURE);
            assert!(String::from_utf8_lossy(&err).contains("exceeds the 1 MiB byte limit"));
        }
        Ok(())
    }

    #[test]
    fn cli_version_hardware_schema_and_usage_work() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run(["version".to_owned()], &mut out, &mut err),
            ExitCode::SUCCESS
        );
        assert_eq!(
            out,
            concat!("corvette-nvr ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
        );

        let mut diagnostic = Vec::new();
        assert_eq!(
            run(["motion-check".to_owned()], &mut diagnostic, &mut err),
            ExitCode::SUCCESS
        );
        let report = String::from_utf8_lossy(&diagnostic);
        for backend in ["baseline", "native"] {
            assert!(report.contains(&format!("{backend}: [Rect {{ left: 12, top: 8, right: 19, bottom: 15 }}] inter_decode=false/true/false")));
        }
        assert!(report.contains("lanes=1\n"));
        let mut hw_out = Vec::new();
        assert_eq!(
            run(["hardware-info".to_owned()], &mut hw_out, &mut err),
            ExitCode::SUCCESS
        );
        assert!(String::from_utf8_lossy(&hw_out).contains("Hardware tier:"));

        let mut schema_out = Vec::new();
        assert_eq!(
            run(["print-schema".to_owned()], &mut schema_out, &mut err),
            ExitCode::SUCCESS
        );
        assert!(String::from_utf8_lossy(&schema_out).contains("\"cameras\""));

        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        assert_eq!(
            run(Vec::<String>::new(), &mut out2, &mut err2),
            ExitCode::FAILURE
        );
        assert!(String::from_utf8_lossy(&err2).contains("Usage:"));
    }

    #[test]
    fn cli_verify_requirements_validate_import_and_serve_work() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let req_dir = root.join("docs").join("requirements");

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(
            [
                "verify-requirements".to_owned(),
                req_dir.display().to_string(),
                root.display().to_string(),
            ],
            &mut out,
            &mut err,
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(String::from_utf8_lossy(&out).contains("15 epics, 90 requirements"));

        let tmp_cfg = std::env::temp_dir().join(format!("corvette_cli_{}.yml", std::process::id()));
        fs::write(
            &tmp_cfg,
            "cameras:\n  front:\n    streams:\n      - url: rtsp://u:p@10.0.0.1/s\n        roles: [detect]\n",
        )
        .expect("write temp config");
        let mut cfg_out = Vec::new();
        let mut cfg_err = Vec::new();
        assert_eq!(
            run(
                ["validate-config".to_owned(), tmp_cfg.display().to_string()],
                &mut cfg_out,
                &mut cfg_err,
            ),
            ExitCode::SUCCESS
        );
        let stdout = String::from_utf8_lossy(&cfg_out);
        assert!(stdout.contains("rtsp://***@10.0.0.1/s"));
        assert!(!stdout.contains("u:p"));

        let mut serve_out = Vec::new();
        let mut serve_err = Vec::new();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            run_serve_with_cancel(&tmp_cfg, cancel, &mut serve_out, &mut serve_err, None),
            ExitCode::SUCCESS
        );
        assert!(String::from_utf8_lossy(&serve_out).contains("Supervisor stopped: 1 cameras"));

        let frigate_cfg =
            std::env::temp_dir().join(format!("corvette_frigate_{}.yml", std::process::id()));
        fs::write(
            &frigate_cfg,
            "detectors:\n  ds:\n    type: deepstack\ncameras:\n  porch:\n    ffmpeg:\n      inputs:\n        - path: rtsp://u:p@10.0.0.2/s\n          roles: [detect]\n",
        )
        .expect("write frigate config");
        let mut imp_out = Vec::new();
        let mut imp_err = Vec::new();
        assert_eq!(
            run(
                [
                    "import-frigate-config".to_owned(),
                    frigate_cfg.display().to_string(),
                ],
                &mut imp_out,
                &mut imp_err,
            ),
            ExitCode::SUCCESS
        );
        assert!(String::from_utf8_lossy(&imp_out).contains("detectors.ds"));

        let _ = fs::remove_file(&tmp_cfg);
        let _ = fs::remove_file(&frigate_cfg);

        let mut miss_out = Vec::new();
        let mut miss_err = Vec::new();
        assert_eq!(
            run(["validate-config".to_owned()], &mut miss_out, &mut miss_err),
            ExitCode::FAILURE
        );
        assert_eq!(
            run(
                ["import-frigate-config".to_owned()],
                &mut miss_out,
                &mut miss_err
            ),
            ExitCode::FAILURE
        );
        assert_eq!(
            run(["serve".to_owned()], &mut miss_out, &mut miss_err),
            ExitCode::FAILURE
        );
        let mut bad_serve_err = Vec::new();
        assert_eq!(
            run(
                ["serve".to_owned(), "/nonexistent/cfg.yml".to_owned()],
                &mut miss_out,
                &mut bad_serve_err
            ),
            ExitCode::FAILURE
        );
        assert!(String::from_utf8_lossy(&bad_serve_err).contains("Failed to read"));
    }
}
