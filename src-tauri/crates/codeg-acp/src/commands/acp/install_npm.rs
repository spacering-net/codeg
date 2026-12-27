//! The npm install pipeline: streaming global / user-prefix installs and uninstalls.

use super::*;

/// Official npm registry URL – used to bypass local mirror configurations that
/// may not have synced niche packages like `@agentclientprotocol/*`.
pub const NPM_OFFICIAL_REGISTRY: &str = "https://registry.npmjs.org";

/// Force npm to install platform-specific `optionalDependencies`. Several agents
/// ship their native CLI as a per-platform optional package — e.g.
/// `@xai-official/grok` runs out of one like `@xai-official/grok-darwin-arm64`.
/// npm includes optional deps by default, but a machine with `omit=optional` in
/// its `.npmrc` (or `npm_config_omit` in the environment) silently skips them,
/// so the install "succeeds" yet the agent fails at launch with "native binary
/// not found for <platform>". `--include` wins over `--omit` regardless of
/// order and a CLI flag outranks any `.npmrc`, so passing it unconditionally
/// guarantees the native binary lands no matter how npm is configured. Harmless
/// for agents without optional deps.
pub(super) const NPM_INCLUDE_OPTIONAL: &str = "--include=optional";
/// Take what [`download_npm_package_streaming`] left in npm's cache as it is,
/// and ask the registry only for what isn't there.
pub(super) const NPM_PREFER_CACHE: &str = "--prefer-offline";
/// npm ≥7 hides lifecycle-script output by default. hermes-agent's postinstall
/// runs a multi-minute runtime bootstrap (pinned upstream checkout + isolated
/// venv sync); without this flag the install log goes silent for the whole
/// bootstrap, which reads as a hang (codeg imposes no timeout on npm). Grok's
/// postinstall only unpacks its binary and other agents' packages have no
/// meaningful install scripts, so for them this adds a few lines at most.
pub(super) const NPM_FOREGROUND_SCRIPTS: &str = "--foreground-scripts";
/// CLI override forcing lifecycle scripts ON. A user-level
/// `ignore-scripts=true` (.npmrc or npm_config_ignore_scripts) makes `npm
/// install` "succeed" while silently skipping postinstall — for hermes-agent
/// the postinstall IS the install (pinned upstream checkout + isolated venv),
/// so the result is a `hermes` shim with no runtime behind it, recorded as
/// installed. CLI config outranks .npmrc/env (verified empirically), and the
/// user's explicit Install action for THIS package is consent to run its
/// install process. Applied only to packages that need it
/// (`npm_package_requires_scripts`), so every other agent keeps honoring the
/// user's global script policy.
pub(super) const NPM_RUN_SCRIPTS_OVERRIDE: &str = "--ignore-scripts=false";

/// The flags that let `package`'s own install scripts run, for the packages
/// whose install needs those scripts ([`npm_package_requires_scripts`]); none
/// for any other package.
///
/// [`NPM_RUN_SCRIPTS_OVERRIDE`] stopped being enough with npm 12, which runs no
/// install script it was not told to: npm 12.2.1 skipped hermes-agent's
/// postinstall under `--ignore-scripts=false` ("install scripts blocked
/// because they are not covered by allowScripts"). A global install or an
/// `npx` run has no project `package.json` to hold an `allowScripts` policy,
/// so npm takes `--allow-scripts=<name>` for those, matched against the
/// package's resolved registry identity: it covers the package being
/// installed and none of its dependencies. npm 9.6.7, 10.2.4, 10.8.2 and
/// 11.17.0 accept the flag without a warning and run the script as before
/// (11.17.0 and 12.2.2 likewise for a scoped name, `@xai-official/grok`).
pub(super) fn npm_run_scripts_args(package: &str) -> Vec<String> {
    if !npm_package_requires_scripts(package) {
        return Vec::new();
    }
    vec![
        NPM_RUN_SCRIPTS_OVERRIDE.to_string(),
        format!("--allow-scripts={}", package_name_from_spec(package)),
    ]
}

/// Env var that makes Node's own `fetch` read `HTTP_PROXY`/`HTTPS_PROXY`/
/// `NO_PROXY` (Node ≥24; earlier runtimes ignore an unknown variable).
///
/// Node's `fetch` (undici) is the one hop of an install that ignores the proxy
/// environment — npm, git and uv all read it. hermes-agent's postinstall
/// downloads its pinned uv binary with `fetch`, so behind a proxy the whole
/// bootstrap dies on `Downloading uv ...` with a bare `fetch failed` while
/// every other step of it would have gone through. Set only when the
/// environment doesn't already carry the variable, so a user who set it (either
/// way) still decides.
pub(super) const NODE_ENV_PROXY_VAR: &str = "NODE_USE_ENV_PROXY";

/// Whether an npm package's lifecycle scripts are load-bearing for the
/// install, so codeg's install lets them run ([`npm_run_scripts_args`]):
///
/// - hermes-agent ([`npm_package_bootstraps_runtime`]): its postinstall
///   bootstraps the entire Python runtime the `hermes` bin execs into, so
///   skipping it yields a broken command.
/// - `@xai-official/grok`: only its postinstall points `~/.grok/bin/grok` at
///   the build just installed and records that copy as npm's (see
///   [`grok_native_install`]). Skipping it leaves the package's launcher to
///   unpack a build there on its first run and to run whatever
///   `~/.grok/bin/grok` is from then on, so an upgrade never reaches it (on
///   npm 12.2.2, an upgrade from 1.0.70 to 1.0.77 still ran 1.0.70), and the
///   copy `npm uninstall -g` leaves records no installer.
pub(super) fn npm_package_requires_scripts(package: &str) -> bool {
    npm_package_bootstraps_runtime(package)
        || package_name_from_spec(package) == "@xai-official/grok"
}

/// Whether an npm package is a bootstrap wrapper: its postinstall downloads
/// the runtime its bin execs into, so the install can die inside those
/// downloads ([`annotate_npm_bootstrap_failure`]) or leave a bin with no
/// runtime behind it. Only the hermes-agent community bridge today.
pub(super) fn npm_package_bootstraps_runtime(package: &str) -> bool {
    package_name_from_spec(package) == "hermes-agent"
}

/// Name the proxy when a bootstrap package's install died inside the wrapper's
/// own downloads. `NODE_ENV_PROXY_VAR` covers Node ≥24; what remains is a
/// proxied machine on an older Node, where nothing codeg can pass makes that
/// `fetch` go through — worth spelling out, because npm reports it as a bare
/// `fetch failed` that says nothing about a proxy.
pub(super) fn annotate_npm_bootstrap_failure(package: &str, err: AcpError) -> AcpError {
    if !npm_package_bootstraps_runtime(package) {
        return err;
    }
    let AcpError::Protocol(message) = &err else {
        return err;
    };
    let download_failed = message.contains("fetch failed")
        || message.contains("Failed to download")
        || message.contains("aborted due to timeout");
    if !download_failed {
        return err;
    }
    AcpError::Protocol(format!(
        "{message}\n\nThe bootstrap downloads its runtime from github.com with Node's own \
         fetch, which reads HTTP(S)_PROXY only on Node 24+. Behind a proxy on an older \
         Node, upgrade Node or run the official installer — codeg picks up a `hermes` \
         on PATH."
    ))
}

/// Name the proxy when npm refused to parse the proxy address itself.
///
/// npm resolves `HTTP(S)_PROXY` with WHATWG `new URL()`, where a scheme may not
/// start with a digit, so a bare `127.0.0.1:7890` aborts the install with a
/// context-free `ERR_INVALID_URL` before any network I/O — no mention of a
/// proxy, no mention of which variable. codeg normalizes the address it exports
/// from Settings, so what reaches here is an externally-provided value (docker
/// `-e`, a shell export) that the startup contract leaves untouched.
pub(super) fn annotate_npm_proxy_url_failure(err: AcpError) -> AcpError {
    let AcpError::Protocol(message) = &err else {
        return err;
    };
    if !message.contains("ERR_INVALID_URL") && !message.contains("Invalid URL") {
        return err;
    }
    let offenders = crate::network::proxy::proxy_env_vars_missing_scheme();
    if offenders.is_empty() {
        return err;
    }
    AcpError::Protocol(format!(
        "{message}\n\nnpm could not parse the proxy address in {} — it has no scheme. \
         npm requires one (codeg's own HTTP client does not, which is why updates still \
         work). Set it to a full URL, e.g. `http://127.0.0.1:7890`.",
        offenders.join(", ")
    ))
}

/// How many lines [`summarize_npm_stderr`] keeps, and how long it lets them be.
///
/// A tracing line ends up in a log file and in the user's bug report, so it is
/// capped twice: eight lines (enough for the warnings of one install, short
/// enough to read) and 1200 characters (a mirror's error page or a
/// postinstall's message can be a whole page on one line).
pub(super) const NPM_STDERR_SUMMARY_LINES: usize = 8;
pub(super) const NPM_STDERR_SUMMARY_CHARS: usize = 1200;

/// The lines of an npm run's stderr worth keeping in the tracing log.
///
/// The install log the user sees already streams every line; this is the
/// smaller, greppable record that survives in a log file, and npm is noisy
/// enough that keeping all of it is worse than keeping none. A successful run
/// contributes only its warnings — an `npm warn EBADPLATFORM`/`EPERM` about a
/// skipped optional package is exactly the signal issue #1446 needed and did
/// not have. A failed run contributes those lines plus the tail of the log,
/// because its real cause is often a plain line npm never tagged (a mirror's
/// HTML error page, a Node assertion, a postinstall's own message).
///
/// At most [`NPM_STDERR_SUMMARY_LINES`] lines, cut on a **character** boundary:
/// npm prints OEM-codepage bytes on a localized Windows and the collected
/// stderr is already lossily decoded, so a byte slice would panic on the first
/// multi-byte character.
pub(super) fn summarize_npm_stderr(stderr: &str, failed: bool) -> String {
    // Case-insensitive signals of a skipped or refused step. `err!` covers
    // npm 6's `npm ERR!`, and the `E*` codes cover the filesystem and network
    // refusals an install turns on.
    const SIGNALS: &[&str] = &[
        "npm warn",
        "npm error",
        "err!",
        "optional",
        "ebadplatform",
        "eperm",
        "ebusy",
        "etimedout",
        "enoent",
        "eexist",
        "eacces",
    ];
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut picked: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            SIGNALS.iter().any(|signal| lower.contains(*signal))
        })
        .collect();
    if picked.is_empty() && failed {
        // Nothing npm tagged: the tail says more than nothing at all.
        picked = lines
            .iter()
            .copied()
            .skip(lines.len().saturating_sub(NPM_STDERR_SUMMARY_LINES))
            .collect();
    }
    let kept: Vec<&str> = picked.into_iter().take(NPM_STDERR_SUMMARY_LINES).collect();
    kept.join("\n")
        .chars()
        .take(NPM_STDERR_SUMMARY_CHARS)
        .collect()
}

/// Run an npm command with piped stdout/stderr, streaming each line as a log event.
/// Returns (success: bool, collected_stderr: String) so callers can inspect errors.
///
/// Its outcome goes to the tracing log too, the only record that survives the
/// install: the frontend log the user watches is transient, and a silent
/// `optionalDependency` skip (issue #1446) leaves no trace in it at all. So a
/// success with warnings is a `warn`, one without is an `info`, and a failure
/// is a `warn` naming the exit code, with [`summarize_npm_stderr`] as the body.
pub(super) async fn run_npm_streaming(
    args: &[&str],
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(bool, String), AcpError> {
    use tokio::io::BufReader;

    let mut cmd = crate::process::tokio_command("npm");
    for arg in args {
        cmd.arg(arg);
    }
    if std::env::var_os(NODE_ENV_PROXY_VAR).is_none() {
        cmd.env(NODE_ENV_PROXY_VAR, "1");
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    tracing::info!(
        target: "codeg_lib::commands::acp",
        task_id = %task_id,
        args = ?args,
        "[acp][npm] starting npm command"
    );
    let started = std::time::Instant::now();

    let mut child = cmd
        .spawn()
        .map_err(|e| AcpError::protocol(format!("failed to spawn npm: {e}")))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let emitter_clone = emitter.clone();
    let task_id_owned = task_id.to_string();

    // `collect_lines_lossy` (not `Lines`/`next_line()`) matters here: npm can
    // emit OEM-codepage bytes (e.g. GBK on a zh-CN Windows) for localized
    // OS-level error text, which `next_line()` chokes on and silently drops —
    // truncating both the live install log and the stderr this function
    // returns for the caller's error message.
    let stdout_handle = tokio::spawn({
        let emitter = emitter_clone.clone();
        let task_id = task_id_owned.clone();
        async move {
            if let Some(out) = stdout {
                crate::process::collect_lines_lossy(BufReader::new(out), |line| {
                    emit_agent_install_event(&emitter, &task_id, AgentInstallEventKind::Log, line);
                })
                .await;
            }
        }
    });

    let stderr_handle = tokio::spawn({
        let emitter = emitter_clone;
        let task_id = task_id_owned;
        async move {
            match stderr {
                Some(err) => {
                    crate::process::collect_lines_lossy(BufReader::new(err), |line| {
                        emit_agent_install_event(
                            &emitter,
                            &task_id,
                            AgentInstallEventKind::Log,
                            line,
                        );
                    })
                    .await
                }
                None => String::new(),
            }
        }
    });

    let (_, stderr_result) = tokio::join!(stdout_handle, stderr_handle);
    let collected_stderr = stderr_result.unwrap_or_default();

    let status = child
        .wait()
        .await
        .map_err(|e| AcpError::protocol(format!("failed to wait for npm process: {e}")))?;

    let elapsed_ms = started.elapsed().as_millis();
    let summary = summarize_npm_stderr(&collected_stderr, !status.success());
    if status.success() {
        if summary.is_empty() {
            tracing::info!(
                target: "codeg_lib::commands::acp",
                task_id = %task_id,
                elapsed_ms = %elapsed_ms,
                "[acp][npm] npm command finished"
            );
        } else {
            tracing::warn!(
                target: "codeg_lib::commands::acp",
                task_id = %task_id,
                elapsed_ms = %elapsed_ms,
                summary = %summary,
                "[acp][npm] npm command finished with warnings"
            );
        }
    } else {
        tracing::warn!(
            target: "codeg_lib::commands::acp",
            task_id = %task_id,
            exit_code = ?status.code(),
            elapsed_ms = %elapsed_ms,
            summary = %summary,
            "[acp][npm] npm command failed"
        );
    }

    Ok((status.success(), collected_stderr))
}

/// Held while an agent's global npm package is installed, replaced or
/// removed. They share one folder, and two npm commands at once leave each
/// other's packages half done there.
static NPM_GLOBAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Waits until no other agent's package is being changed.
pub(super) async fn npm_global() -> tokio::sync::MutexGuard<'static, ()> {
    NPM_GLOBAL.lock().await
}

/// The folder in [`binary_cache::cache_dir`] a package is installed into only
/// to have it downloaded.
const NPM_DOWNLOAD_DIR: &str = "npm-download";

/// Get `package` with everything it depends on into npm's cache, by installing
/// it into a folder that is thrown away: `npm cache add` would fetch the one
/// package alone, without its dependencies and platform builds. Nothing that
/// is installed is touched. The caller holds [`npm_global`].
pub(super) async fn download_npm_package_streaming(
    package: &str,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let folder = binary_cache::cache_dir()?.join(NPM_DOWNLOAD_DIR);
    // One that was cut short left its own.
    let _ = tokio::fs::remove_dir_all(&folder).await;
    tokio::fs::create_dir_all(&folder).await.map_err(|e| {
        AcpError::protocol(format!("failed to create {}: {e}", folder.display()))
    })?;
    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!("Downloading {package}"),
    );
    let args = npm_download_args(package, &folder);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let downloaded = run_npm_streaming(&args, task_id, emitter).await;
    let lacks_program = lacks_its_program(package, &folder);
    let _ = tokio::fs::remove_dir_all(&folder).await;
    match downloaded? {
        (true, stderr) if lacks_program => Err(npm_download_failure(
            package,
            &format!("npm left out its program for this computer\n{stderr}"),
        )),
        (true, _) => Ok(()),
        (false, stderr) => Err(npm_download_failure(package, &stderr)),
    }
}

/// Whether npm, installing `package` under `prefix`, went on without the
/// program it brings for this computer: npm doesn't fail for that.
fn lacks_its_program(package: &str, prefix: &Path) -> bool {
    let name = package_name_from_spec(package);
    [prefix.join("lib").join("node_modules"), prefix.join("node_modules")]
        .into_iter()
        .map(|modules| name.split('/').fold(modules, |dir, part| dir.join(part)))
        .any(|dir| crate::acp::npm_package::lacks_platform_build(&dir, prefix))
}

/// `package`'s own scripts run where it is installed, not here.
pub(super) fn npm_download_args(package: &str, folder: &Path) -> Vec<String> {
    vec![
        "install".to_string(),
        "-g".to_string(),
        format!("--prefix={}", folder.display()),
        "--ignore-scripts".to_string(),
        NPM_INCLUDE_OPTIONAL.to_string(),
        format!("--registry={NPM_OFFICIAL_REGISTRY}"),
        package.to_string(),
    ]
}

pub(super) fn npm_download_failure(package: &str, stderr: &str) -> AcpError {
    let failed = AcpError::protocol(format!(
        "npm could not download {package}, and nothing was changed\n{}",
        stderr.trim()
    ));
    match annotate_npm_proxy_url_failure(failed) {
        AcpError::Protocol(message) => AcpError::DownloadFailed(message),
        other => other,
    }
}

/// Install an npm package globally, streaming progress, with the proxy
/// diagnostic attached to every failure. `downloaded`: by
/// [`download_npm_package_streaming`], just before.
///
/// The annotation lives here rather than at the call sites so it covers each
/// entry point and cannot be forgotten by the next one.
pub(super) async fn install_npm_global_package_streaming(
    package: &str,
    downloaded: bool,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    install_npm_global_package_streaming_inner(package, downloaded, task_id, emitter)
        .await
        .map_err(annotate_npm_proxy_url_failure)
}

pub(super) async fn install_npm_global_package_streaming_inner(
    package: &str,
    downloaded: bool,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let registry_arg = format!("--registry={NPM_OFFICIAL_REGISTRY}");
    let mut package_args = npm_run_scripts_args(package);
    if downloaded {
        package_args.push(NPM_PREFER_CACHE.to_string());
    }

    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!("$ npm install -g {NPM_INCLUDE_OPTIONAL} {package}"),
    );

    let mut args = vec!["install", "-g", NPM_INCLUDE_OPTIONAL, NPM_FOREGROUND_SCRIPTS];
    args.extend(package_args.iter().map(String::as_str));
    args.push(&registry_arg);
    args.push(package);
    let (success, stderr) = run_npm_streaming(&args, task_id, emitter).await?;

    if !success {
        // EACCES: permission denied — retry with a user-local --prefix so
        // we don't require root/sudo on macOS / Linux.
        if stderr.contains("EACCES") {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "Permission denied, retrying with user prefix...",
            );
            return install_npm_to_user_prefix_streaming(
                package,
                &package_args,
                &registry_arg,
                task_id,
                emitter,
            )
            .await;
        }

        // EEXIST: file conflict — retry with --force to overwrite
        if stderr.contains("EEXIST") {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "File conflict, retrying with --force...",
            );
            let mut retry_args = vec![
                "install",
                "-g",
                "--force",
                NPM_INCLUDE_OPTIONAL,
                NPM_FOREGROUND_SCRIPTS,
            ];
            retry_args.extend(package_args.iter().map(String::as_str));
            retry_args.push(&registry_arg);
            retry_args.push(package);
            let (retry_success, retry_stderr) =
                run_npm_streaming(&retry_args, task_id, emitter).await?;
            if !retry_success {
                if retry_stderr.contains("EACCES") {
                    emit_agent_install_event(
                        emitter,
                        task_id,
                        AgentInstallEventKind::Log,
                        "Permission denied on --force retry, falling back to user prefix...",
                    );
                    return install_npm_to_user_prefix_streaming(
                        package,
                        &package_args,
                        &registry_arg,
                        task_id,
                        emitter,
                    )
                    .await;
                }
                let err = retry_stderr.trim().to_string();
                let msg = if err.is_empty() {
                    "failed to install npm package globally (with --force)".to_string()
                } else {
                    format!("failed to install npm package globally (with --force): {err}")
                };
                return Err(AcpError::protocol(msg));
            }
            return Ok(());
        }

        let err = stderr.trim().to_string();
        let msg = if err.is_empty() {
            "failed to install npm package globally".to_string()
        } else {
            format!("failed to install npm package globally: {err}")
        };
        return Err(AcpError::protocol(msg));
    }

    Ok(())
}

/// Fallback: install an npm package into a user-local prefix (`~/.codeg/npm-global/`)
/// when the system global prefix is not writable (EACCES). `package_args`: what
/// this install of `package` takes besides.
pub(super) async fn install_npm_to_user_prefix_streaming(
    package: &str,
    package_args: &[String],
    registry_arg: &str,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let prefix = crate::process::user_npm_prefix().ok_or_else(|| {
        AcpError::protocol(
            "npm install -g failed with EACCES and could not determine home directory for fallback"
                .to_string(),
        )
    })?;

    // Ensure the prefix directory exists.
    tokio::fs::create_dir_all(&prefix).await.map_err(|e| {
        AcpError::protocol(format!(
            "failed to create user npm prefix {}: {e}",
            prefix.display()
        ))
    })?;

    let prefix_arg = format!("--prefix={}", prefix.display());

    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!(
            "$ npm install -g {NPM_INCLUDE_OPTIONAL} --prefix={} {package}",
            prefix.display()
        ),
    );

    let mut args = vec!["install", "-g", NPM_INCLUDE_OPTIONAL, NPM_FOREGROUND_SCRIPTS];
    args.extend(package_args.iter().map(String::as_str));
    args.push(&prefix_arg);
    args.push(registry_arg);
    args.push(package);
    let (success, stderr) = run_npm_streaming(&args, task_id, emitter).await?;

    if !success {
        // EEXIST in the user prefix: retry with --force to overwrite stale files
        // from a previous installation.
        if stderr.contains("EEXIST") {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "File conflict in user prefix, retrying with --force...",
            );
            let mut force_args = vec![
                "install",
                "-g",
                "--force",
                NPM_INCLUDE_OPTIONAL,
                NPM_FOREGROUND_SCRIPTS,
            ];
            force_args.extend(package_args.iter().map(String::as_str));
            force_args.push(&prefix_arg);
            force_args.push(registry_arg);
            force_args.push(package);
            let (force_success, force_stderr) =
                run_npm_streaming(&force_args, task_id, emitter).await?;
            if !force_success {
                let err = force_stderr.trim().to_string();
                let msg = if err.is_empty() {
                    format!(
                        "failed to install npm package (user prefix {}, --force)",
                        prefix.display()
                    )
                } else {
                    format!(
                        "failed to install npm package (user prefix {}, --force): {err}",
                        prefix.display()
                    )
                };
                return Err(AcpError::protocol(msg));
            }
            // --force succeeded, fall through to PATH setup below.
        } else {
            let err = stderr.trim().to_string();
            let msg = if err.is_empty() {
                format!(
                    "failed to install npm package globally (user prefix {})",
                    prefix.display()
                )
            } else {
                format!(
                    "failed to install npm package globally (user prefix {}): {err}",
                    prefix.display()
                )
            };
            return Err(AcpError::protocol(msg));
        }
    }

    // Make sure the user prefix bin dir is in PATH for subsequent `which` lookups.
    crate::process::ensure_user_npm_prefix_in_path();

    Ok(())
}

pub(super) async fn uninstall_npm_global_package(package: &str) -> Result<(), AcpError> {
    let package_name = package_name_from_spec(package);

    if !package_name.is_empty() {
        // Try uninstalling from the default global prefix.
        let output = crate::process::tokio_command("npm")
            .arg("uninstall")
            .arg("-g")
            .arg(&package_name)
            .output()
            .await
            .map_err(|e| AcpError::protocol(format!("failed to run npm uninstall -g: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // EACCES: the package may have been installed to the user-local
            // prefix via the EACCES fallback — try uninstalling from there.
            if stderr.contains("EACCES") {
                return uninstall_npm_from_user_prefix(&package_name).await;
            }
            let err = stderr.trim().to_string();
            let msg = if err.is_empty() {
                "failed to uninstall npm package globally".to_string()
            } else {
                format!("failed to uninstall npm package globally: {err}")
            };
            return Err(AcpError::protocol(msg));
        }

        // Also try removing from the user prefix (best-effort) in case the
        // package was installed in both locations.
        let _ = uninstall_npm_from_user_prefix(&package_name).await;
    }

    Ok(())
}

/// Uninstall an npm package from the user-local prefix (`~/.codeg/npm-global/`).
pub(super) async fn uninstall_npm_from_user_prefix(package_name: &str) -> Result<(), AcpError> {
    let prefix = match crate::process::user_npm_prefix() {
        Some(p) if p.exists() => p,
        _ => return Ok(()),
    };

    let prefix_arg = format!("--prefix={}", prefix.display());
    let output = crate::process::tokio_command("npm")
        .arg("uninstall")
        .arg("-g")
        .arg(&prefix_arg)
        .arg(package_name)
        .output()
        .await
        .map_err(|e| {
            AcpError::protocol(format!(
                "failed to run npm uninstall -g with user prefix: {e}"
            ))
        })?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if err.is_empty() {
            format!(
                "failed to uninstall npm package from user prefix (exit code {})",
                output.status.code().unwrap_or(-1)
            )
        } else {
            format!("failed to uninstall npm package from user prefix: {err}")
        };
        return Err(AcpError::protocol(msg));
    }

    Ok(())
}
