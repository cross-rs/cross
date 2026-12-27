use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use crate::ImageTarget;
use crate::test_util::{gha_escape, strip_ansi};
use crate::util::{
    DEFAULT_PLATFORMS, cargo_metadata, get_cargo_workspace, get_matrix, gha_error, gha_output,
    gha_print,
};
use clap::Parser;
use cross::docker::{self, BuildCommandExt, BuildResultExt, ImagePlatform, Progress};
use cross::shell::MessageInfo;
use cross::{CommandExt, Stream, ToUtf8};
use eyre::Context;

#[derive(Parser, Debug)]
pub struct BuildDockerImage {
    #[clap(long, hide = true, env = "GITHUB_REF_TYPE")]
    pub ref_type: Option<String>,
    #[clap(long, hide = true, env = "GITHUB_REF_NAME")]
    ref_name: Option<String>,
    /// Pass extra flags to the build
    #[clap(long, env = "CROSS_BUILD_OPTS")]
    build_opts: Option<String>,
    #[clap(action, long = "latest", hide = true, env = "LATEST")]
    is_latest: bool,
    /// Specify a tag to use instead of the derived one, eg `local`
    #[clap(long)]
    pub tag: Option<String>,
    /// Repository name for image.
    #[clap(long, default_value = docker::CROSS_IMAGE)]
    pub repository: String,
    /// Newline separated labels
    #[clap(long, env = "LABELS")]
    /// Print but do not execute the build commands.
    pub labels: Option<String>,
    #[clap(long)]
    pub dry_run: bool,
    /// Force a push when `--push` is set, but not `--tag`
    #[clap(long, hide = true)]
    pub force: bool,
    /// Push build to registry.
    #[clap(short, long)]
    pub push: bool,
    /// Set output to /dev/null
    #[clap(short, long)]
    pub no_output: bool,
    /// Docker build progress output type.
    #[clap(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["auto", "plain", "tty"]),
    )]
    pub progress: Option<String>,
    /// Do not load from cache when building the image.
    #[clap(long)]
    pub no_cache: bool,
    /// Option `--cache-to` for docker, only would work if push is not set to true
    ///
    /// Additionally you can use {base_name} to replace with base name of the image
    /// If not specified, would not be passed to docker unless `--push` is used
    #[clap(long)]
    pub cache_to: Option<String>,
    /// Option `--cache-from` for docker, would only work if engine supports cache from type and no_cache is not set to true
    ///
    /// Additionally you can use {base_name} to replace with base name of the image
    #[clap(long, default_value = "type=registry,ref={base_name}:main")]
    pub cache_from: String,
    /// Continue building images even if an image fails to build.
    #[clap(long)]
    pub no_fastfail: bool,
    /// Container engine (such as docker or podman).
    #[clap(long)]
    pub engine: Option<String>,
    /// If no target list is provided, parse list from CI.
    #[clap(long)]
    pub from_ci: bool,
    /// Additional build arguments to pass to Docker.
    #[clap(long)]
    pub build_arg: Vec<String>,
    // [os/arch[/variant]=]toolchain
    #[clap(long, short = 'a', action = clap::builder::ArgAction::Append)]
    pub platform: Vec<ImagePlatform>,
    /// Targets to build for
    #[clap()]
    pub targets: Vec<ImageTarget>,
}

fn locate_dockerfile(
    target: ImageTarget,
    docker_root: &Path,
    cross_toolchain_root: &Path,
) -> cross::Result<(ImageTarget, String)> {
    let dockerfile_name = format!("Dockerfile.{target}");
    let dockerfile_root = if cross_toolchain_root.join(&dockerfile_name).exists() {
        &cross_toolchain_root
    } else if docker_root.join(&dockerfile_name).exists() {
        &docker_root
    } else {
        eyre::bail!("unable to find dockerfile for target \"{target}\"");
    };
    let dockerfile = dockerfile_root.join(dockerfile_name).to_utf8()?.to_string();
    Ok((target, dockerfile))
}

pub fn build_docker_image(
    BuildDockerImage {
        ref_type,
        ref_name,
        build_opts,
        is_latest,
        tag: tag_override,
        repository,
        labels,
        dry_run,
        force,
        push,
        no_output,
        progress,
        no_cache,
        no_fastfail,
        from_ci,
        build_arg,
        platform,
        cache_from,
        cache_to,
        mut targets,
        ..
    }: BuildDockerImage,
    engine: &docker::Engine,
    msg_info: &mut MessageInfo,
) -> cross::Result<()> {
    // OCI does not support uppercase characters from orga/owner names
    let repository = repository.to_lowercase();
    let metadata = cargo_metadata(msg_info)?;
    let version = metadata
        .get_package("cross")
        .expect("cross expected in workspace")
        .version
        .clone();
    if targets.is_empty() {
        if from_ci {
            targets = get_matrix()
                .iter()
                .filter(|m| m.os.starts_with("ubuntu"))
                .filter(|m| !m.disabled)
                .map(|m| m.to_image_target())
                .collect();
        } else {
            targets = walkdir::WalkDir::new(metadata.workspace_root.join("docker"))
                .max_depth(1)
                .contents_first(true)
                .into_iter()
                .filter_map(|e| e.ok().filter(|f| f.file_type().is_file()))
                .filter_map(|f| {
                    f.file_name()
                        .to_string_lossy()
                        .strip_prefix("Dockerfile.")
                        .map(ToOwned::to_owned)
                        .map(|s| s.parse().unwrap())
                })
                .collect();
        }
    }
    let gha = std::env::var("GITHUB_ACTIONS").is_ok();
    let mut progress = progress.map(|x| x.parse().unwrap());
    if gha {
        progress = Some(Progress::Plain);
    }
    let root = metadata.workspace_root;
    let docker_root = root.join("docker");
    let cross_toolchains_root = docker_root.join("cross-toolchains").join("docker");
    let targets = targets
        .into_iter()
        .map(|t| locate_dockerfile(t, &docker_root, &cross_toolchains_root))
        .collect::<cross::Result<Vec<_>>>()?;

    let platforms = if platform.is_empty() {
        DEFAULT_PLATFORMS.to_vec()
    } else {
        platform
    };

    let mut results = vec![];
    for (platform, (target, dockerfile)) in targets
        .iter()
        .flat_map(|t| platforms.iter().map(move |p| (p, t)))
    {
        if gha && targets.len() > 1 {
            gha_print("::group::Build {target}");
        } else {
            msg_info.note(format_args!("Build {target} for {}", platform.target))?;
        }
        let mut docker_build = engine.command();
        docker_build.invoke_build_command();
        let has_buildkit = docker::Engine::has_buildkit();
        docker_build.current_dir(&docker_root);

        let docker_platform = platform.docker_platform();
        let mut dockerfile = dockerfile.clone();
        let uppercase_triple = target.name.to_ascii_uppercase().replace('-', "_");
        let triple_arg = format!("CROSS_TARGET_TRIPLE={}", uppercase_triple);
        let mut docker_args = vec![
            "--platform",
            docker_platform.as_str(),
            "--build-arg",
            &triple_arg,
        ];
        // add our platform, and determine if we need to use a native docker image
        if has_native_image(docker_platform.as_str(), target, msg_info)? {
            let dockerfile_name = match target.sub.as_deref() {
                Some(sub) => format!("Dockerfile.native.{sub}"),
                None => "Dockerfile.native".to_owned(),
            };
            let dockerfile_path = docker_root.join(&dockerfile_name);
            if !dockerfile_path.exists() {
                eyre::bail!(
                    "unable to find native dockerfile named {dockerfile_name} for target {target}."
                );
            }
            dockerfile = dockerfile_path.to_utf8()?.to_string();
        }

        if push {
            docker_build.arg("--push");
        } else if engine.kind.supports_output_flag() && no_output {
            docker_build.args(["--output", "type=tar,dest=/dev/null"]);
        } else if no_output {
            msg_info.fatal("cannot specify `--no-output` with engine that does not support the `--output` flag", 1);
        } else if has_buildkit {
            docker_build.arg("--load");
        }

        let mut tags = vec![];

        match (ref_type.as_deref(), ref_name.as_deref()) {
            (Some(ref_type), Some(ref_name)) => tags.extend(determine_image_name(
                target,
                &repository,
                ref_type,
                ref_name,
                is_latest,
                &version,
            )?),
            _ => {
                if push && tag_override.is_none() {
                    panic!(
                        "Refusing to push without tag or branch. Specify a repository and tag with `--repository <repository> --tag <tag>`"
                    )
                }
                tags.push(target.image_name(&repository, "local"));
            }
        }

        if let Some(ref tag) = tag_override {
            tags = vec![target.image_name(&repository, tag)];
        }

        if engine.kind.supports_pull_flag() {
            docker_args.push("--pull");
        }
        let base_name = format!("{repository}/{}", target.name);
        let cache_from_ref = cache_from.replace("{base_name}", &base_name);
        if no_cache {
            docker_args.push("--no-cache");
        } else if engine.kind.supports_cache_from_type() {
            docker_args.extend(["--cache-from", &cache_from_ref]);
        } else {
            // we can't use `image_name` since podman doesn't support tags
            // with `--cache-from`. podman only supports an image format
            // of registry/repo although it does when pulling images. this
            // affects building from cache with target+subs images since we
            // can't use caches from registry. this is only an issue if
            // building with podman without a local cache, which never
            // happens in practice.
            docker_args.extend(["--cache-from", &base_name]);
        }

        if push {
            docker_build.args(["--cache-to", "type=inline"]);
        } else if let Some(ref cache_to) = cache_to {
            docker_build.args(["--cache-to", &cache_to.replace("{base_name}", &base_name)]);
        }

        for tag in &tags {
            docker_build.args(["--tag", tag]);
        }

        for label in labels
            .as_deref()
            .unwrap_or("")
            .split('\n')
            .filter(|s| !s.is_empty())
        {
            docker_build.args(["--label", label]);
        }

        docker_build.cross_labels(&target.name, platform.target.triple());
        docker_build.args(["--file", &dockerfile]);

        docker_build.progress(progress)?;
        docker_build.verbose(msg_info.verbosity);
        for arg in &build_arg {
            docker_args.extend(["--build-arg", arg]);
        }

        let opts = match &build_opts {
            Some(opts) => docker::Engine::parse_opts(opts)?,
            None => vec![],
        };
        docker_args.extend(opts.iter().map(String::as_str));
        docker_build.args(&docker_args);

        let context = match target.needs_workspace_root_context() {
            true => root.as_path(),
            false => Path::new("."),
        };

        // don't publish a new version if the image in the registry is the same
        let unchanged = !dry_run
            && push
            && (force || gha)
            && match image_unchanged(engine, &tags, &docker_platform, msg_info) {
                Ok(unchanged) => unchanged,
                Err(e) => {
                    let message =
                        format!("comparison with image in registry failed due to `{e:#}`");
                    if gha {
                        gha_print(&format!(
                            "::warning title={}::{}",
                            gha_escape(
                                &format!("{}: could not check if the image changed", target.alt()),
                                true
                            ),
                            gha_escape(&message, false)
                        ));
                    }
                    msg_info.warn(&message)?;
                    false
                }
            };
        if unchanged {
            msg_info.note(format_args!(
                "{} matches the pushed image, skipping push",
                tags[0]
            ))?;
            results.push(Ok(target.clone()));
        } else if !dry_run && (force || !push || gha) {
            let mut build_error = None;
            let inventory = if has_buildkit && takes_inventory(target) {
                take_inventory(
                    engine,
                    target,
                    platform,
                    &dockerfile,
                    &docker_root,
                    &docker_args,
                    progress,
                    gha.then_some(&mut build_error),
                    msg_info,
                )
                .wrap_err_with(|| format!("failed to take inventory of `{target}`"))
            } else {
                Ok(BTreeMap::new())
            };
            let result = match inventory {
                Ok(versions) => {
                    for (tool, version) in versions {
                        docker_build.args([
                            "--label",
                            &format!("{}.version.{tool}={version}", cross::CROSS_LABEL_DOMAIN),
                        ]);
                    }
                    docker_build.arg(context);
                    if gha {
                        docker_build
                            .run_and_get_output_streamed(msg_info, Stream::Stderr, |_| true)
                            .and_then(|(status, stderr)| {
                                build_error = buildkit_error(&stderr);
                                Ok(docker_build.status_result(msg_info, status, None)?)
                            })
                    } else {
                        docker_build.run(msg_info, false)
                    }
                    .engine_warning(engine)
                    .buildkit_warning()
                }
                Err(e) => Err(e),
            };
            if gha {
                if let Err(e) = &result {
                    let message = match build_error {
                        Some(build_error) => format!("build failed\n{build_error}"),
                        None => format!("{e}"),
                    };
                    gha_error(&format!(
                        "file=docker/{dockerfile},title={}::{}",
                        gha_escape(&target.alt(), true),
                        gha_escape(&message, false)
                    ));
                }
            }
            results.push(
                result
                    .map(|_| target.clone())
                    .map_err(|e| (target.clone(), e)),
            );
            if !no_fastfail && results.last().unwrap().is_err() {
                break;
            }
        } else {
            docker_build.arg(context);
            docker_build.print(msg_info)?;
            if !dry_run {
                msg_info.fatal("refusing to push, use --force to override", 1);
            }
        }
        if gha {
            gha_output("image", &tags[0])?;
            gha_output("images", &format!("'{}'", serde_json::to_string(&tags)?))?;
            if targets.len() > 1 {
                gha_print("::endgroup::");
            }
        }
    }
    if gha {
        unsafe {
            std::env::set_var("GITHUB_STEP_SUMMARY", job_summary(&results)?);
        }
    }
    if results.iter().any(|r| r.is_err()) {
        #[allow(unknown_lints, clippy::manual_try_fold)]
        return Err(crate::util::with_section_reports(
            eyre::eyre!("some error(s) encountered"),
            results.into_iter().filter_map(Result::err).map(|e| e.1),
        ));
    }
    Ok(())
}

// labels that change on every CI run, set by prepare-meta and docker/metadata-action
const VOLATILE_LABELS: &[&str] = &[
    "org.opencontainers.image.created",
    "org.opencontainers.image.revision",
    "org.opencontainers.image.version",
];

/// Compares the locally loaded image with each tag in the registry
fn image_unchanged(
    engine: &docker::Engine,
    tags: &[String],
    platform: &str,
    msg_info: &mut MessageInfo,
) -> cross::Result<bool> {
    // Read the image we built.
    let mut inspect = engine.subcommand("image");
    inspect.args(["inspect", "--format", "{{json .}}", &tags[0]]);
    let local = inspect_json(inspect, msg_info)
        .wrap_err_with(|| format!("could not inspect local image `{}`", tags[0]))?;
    let local = image_summary(&local["RootFS"]["Layers"], &local["Config"])
        .ok_or_else(|| eyre::eyre!("unexpected `docker image inspect` output for `{}`", tags[0]))?;
    // compare with the remote image for each tag
    // if all tags match the local image, the image is considered unchanged
    // this matters mostly when a new tag is considered.
    for tag in tags {
        let mut inspect = engine.subcommand("buildx");
        inspect.args(["imagetools", "inspect", "--format", "{{json .Image}}", tag]);
        let remote = inspect_json(inspect, msg_info)
            .wrap_err_with(|| format!("could not inspect `{tag}` in the registry"))?;
        // multi-platform images give a map keyed by platform
        let remote = match remote.get("rootfs") {
            Some(_) => remote,
            None => remote[platform].clone(),
        };
        let remote =
            image_summary(&remote["rootfs"]["diff_ids"], &remote["config"]).ok_or_else(|| {
                eyre::eyre!("unexpected `imagetools inspect` output for `{tag}` ({platform})")
            })?;
        if remote != local {
            return Ok(false);
        }
    }
    Ok(true)
}

fn inspect_json(
    mut command: std::process::Command,
    msg_info: &mut MessageInfo,
) -> cross::Result<serde_json::Value> {
    let output = command.run_and_get_output(msg_info)?;
    if !output.status.success() {
        eyre::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn image_summary(
    layers: &serde_json::Value,
    config: &serde_json::Value,
) -> Option<serde_json::Value> {
    use serde_json::Value;
    let layers = layers.as_array().filter(|l| !l.is_empty())?;
    let mut config = config.as_object()?.clone();
    if let Some(Value::Object(labels)) = config.get_mut("Labels") {
        for label in VOLATILE_LABELS {
            labels.remove(*label);
        }
    }
    // docker inspect and the OCI config differ in which empty fields they include
    config.retain(|_, v| match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(_) => true,
    });
    Some(serde_json::json!({ "layers": layers, "config": config }))
}

fn takes_inventory(target: &ImageTarget) -> bool {
    get_matrix()
        .iter()
        .any(|t| t.to_image_target() == *target && t.builds_image() && !t.special)
}

#[allow(clippy::too_many_arguments)]
fn take_inventory(
    engine: &docker::Engine,
    target: &ImageTarget,
    platform: &ImagePlatform,
    dockerfile: &str,
    docker_root: &Path,
    docker_args: &[&str],
    progress: Option<Progress>,
    build_error: Option<&mut Option<String>>,
    msg_info: &mut MessageInfo,
) -> cross::Result<BTreeMap<String, String>> {
    let dir = get_cargo_workspace()
        .join("target/cross-inventory")
        .join(format!("{target}-{}", platform.target));
    let out = dir.join("out");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;

    let mut lines: Vec<String> = cross::file::read(dockerfile)?
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    let last_from = lines
        .iter()
        .rposition(|l| l.trim_start().to_ascii_uppercase().starts_with("FROM "))
        .ok_or_else(|| eyre::eyre!("no `FROM` in {dockerfile}"))?;
    let words: Vec<&str> = lines[last_from].split_whitespace().collect();
    let stage = match words.as_slice() {
        [.., r#as, name] if r#as.eq_ignore_ascii_case("as") => (*name).to_owned(),
        _ => {
            lines[last_from].push_str(" AS cross-final");
            "cross-final".to_owned()
        }
    };
    let mut contents = lines.join("\n");
    write!(
        contents,
        "\n\nFROM {stage} AS cross-inventory-probe\n\
         RUN --mount=type=bind,from=cross-inventory-script,source=target_info.sh,target=/cross-inventory.sh \\\n    \
         TARGET={} bash /cross-inventory.sh > /cross-inventory\n\
         FROM scratch AS cross-inventory\n\
         COPY --from=cross-inventory-probe /cross-inventory /\n",
        target.name
    )?;
    let probe_dockerfile = dir.join("Dockerfile");
    std::fs::write(&probe_dockerfile, contents)?;

    let mut probe = engine.command();
    probe.invoke_build_command();
    probe.current_dir(docker_root);
    probe.args(docker_args);
    probe.args([
        "--build-context",
        &format!(
            "cross-inventory-script={}",
            get_cargo_workspace().join("xtask/src").to_utf8()?
        ),
        "--file",
        probe_dockerfile.to_utf8()?,
        "--target",
        "cross-inventory",
        "--output",
        &format!("type=local,dest={}", out.to_utf8()?),
    ]);
    probe.progress(progress)?;
    probe.verbose(msg_info.verbosity);
    probe.arg(".");
    match build_error {
        Some(build_error) => {
            let (status, stderr) =
                probe.run_and_get_output_streamed(msg_info, Stream::Stderr, |_| true)?;
            *build_error = buildkit_error(&stderr);
            probe.status_result(msg_info, status, None)?;
        }
        None => probe.run(msg_info, false)?,
    }

    crate::target_info::parse_versions(&cross::file::read(out.join("cross-inventory"))?)
}

pub fn build_local(
    target: &ImageTarget,
    engine: &docker::Engine,
    msg_info: &mut MessageInfo,
) -> cross::Result<String> {
    let args = BuildDockerImage::try_parse_from([
        "build-docker-image",
        "--tag",
        "local",
        &target.to_string(),
    ])?;
    let image = target.image_name(&args.repository.to_lowercase(), "local");
    build_docker_image(args, engine, msg_info)
        .wrap_err_with(|| format!("failed to build image for `{target}`"))?;
    Ok(image)
}

/// The last lines of the buildkit step that failed and its error, from `--progress plain` output
/// like `#21 103.9 cp: cannot stat ...` followed by `#21 ERROR: process ...`.
fn buildkit_error(output: &str) -> Option<String> {
    let lines: Vec<_> = output.lines().map(strip_ansi).collect();
    let (id, error) = lines.iter().rev().find_map(|l| {
        let (id, rest) = l.strip_prefix('#')?.split_once(' ')?;
        Some((id, rest.strip_prefix("ERROR: ")?))
    })?;
    let prefix = format!("#{id} ");
    let step: Vec<_> = lines
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .filter(|l| !l.starts_with("ERROR: "))
        // strip the timestamp
        .map(|l| match l.split_once(' ') {
            Some((time, rest)) if time.parse::<f64>().is_ok() => rest,
            _ => l,
        })
        .collect();
    let mut tail = step[step.len().saturating_sub(3)..].join("\n");
    if !tail.is_empty() {
        tail.push('\n');
    }
    Some(format!("{tail}ERROR: {error}"))
}

fn has_native_image(
    platform: &str,
    target: &ImageTarget,
    msg_info: &mut MessageInfo,
) -> cross::Result<bool> {
    let note_host_target_detection = |msg_info: &mut MessageInfo| -> cross::Result<()> {
        msg_info.note("using the rust target triple to determine the host triple to determine if the docker platform is native. this may fail if cross-compiling xtask.")
    };

    Ok(match target.sub.as_deref() {
        // FIXME: add additional subs for new Linux distros, such as alpine.
        None | Some("centos") => match (platform, target.name.as_str()) {
            ("linux/386", "i686-unknown-linux-gnu")
            | ("linux/amd64", "x86_64-unknown-linux-gnu")
            | ("linux/arm64" | "linux/arm64/v8", "aarch64-unknown-linux-gnu")
            | ("linux/ppc64le", "powerpc64le-unknown-linux-gnu")
            | ("linux/riscv64", "riscv64gc-unknown-linux-gnu")
            | ("linux/s390x", "s390x-unknown-linux-gnu") => true,
            ("linux/arm/v6", "arm-unknown-linux-gnueabi") if target.is_armv6() => {
                note_host_target_detection(msg_info)?;
                true
            }
            ("linux/arm" | "linux/arm/v7", "armv7-unknown-linux-gnueabihf")
                if target.is_armv7() =>
            {
                note_host_target_detection(msg_info)?;
                true
            }
            _ => false,
        },
        Some(_) => false,
    })
}

pub fn determine_image_name(
    target: &ImageTarget,
    repository: &str,
    ref_type: &str,
    ref_name: &str,
    is_latest: bool,
    version: &str,
) -> cross::Result<Vec<String>> {
    let mut tags = vec![];
    match (ref_type, ref_name) {
        ("tag", ref_name) if ref_name.starts_with('v') => {
            let tag_version = ref_name
                .strip_prefix('v')
                .expect("tag name should start with v");
            if version != tag_version {
                eyre::bail!("git tag does not match package version.")
            }
            tags.push(target.image_name(repository, version));
            // Check for unstable releases, tag stable releases as `latest`
            if is_latest {
                tags.push(target.image_name(repository, "latest"))
            }
        }
        ("branch", ref_name) => {
            if let Some(gh_queue) = ref_name.strip_prefix("gh-readonly-queue/") {
                let (_, source) = gh_queue
                    .split_once('/')
                    .ok_or_else(|| eyre::eyre!("invalid gh-readonly-queue branch name"))?;
                tags.push(target.image_name(repository, source));
            } else {
                tags.push(target.image_name(repository, ref_name));
            }

            if ["staging", "trying"]
                .iter()
                .any(|branch| branch != &ref_name)
            {
                tags.push(target.image_name(repository, "edge"));
            }
        }
        _ => eyre::bail!("no valid choice to pick for image name"),
    }
    Ok(tags)
}

pub fn job_summary(
    results: &[Result<ImageTarget, (ImageTarget, eyre::ErrReport)>],
) -> cross::Result<String> {
    let mut summary = "# SUMMARY\n\n".to_string();
    let success: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    let errors: Vec<_> = results.iter().filter_map(|r| r.as_ref().err()).collect();

    if !success.is_empty() {
        summary.push_str("## Success\n\n| Target |\n| ------ |\n");
    }

    for target in success {
        writeln!(summary, "| {} |", target.alt())?;
    }

    if !errors.is_empty() {
        // TODO: Tee error output and show in summary
        summary.push_str("\n## Errors\n\n| Target |\n| ------ |\n");
    }

    for (target, _) in errors {
        writeln!(summary, "| {target} |")?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buildkit_error_lines() {
        let output = r#"#20 12.1 other step
#21 101.8 + dpkg -x ppc64/libc6_2.43-7_ppc64.deb root-ppc64/
#21 103.9 + dpkg -x ppc64/zlib1g_1%3a1.3.dfsg+really1.3.2-4_ppc64.deb root-ppc64/
#20 12.2 other step
#21 103.9 + cp 'root-ppc64/boot/vmlinu*' kernel
#21 103.9 cp: cannot stat 'root-ppc64/boot/vmlinu*': No such file or directory
#21 ERROR: process "/bin/sh -c /linux-image.sh powerpc64" did not complete successfully: exit code: 1
------
ERROR: failed to build: failed to solve: process "/bin/sh -c /linux-image.sh powerpc64" did not complete successfully: exit code: 1
"#;
        assert_eq!(
            buildkit_error(output).unwrap(),
            r#"+ dpkg -x ppc64/zlib1g_1%3a1.3.dfsg+really1.3.2-4_ppc64.deb root-ppc64/
+ cp 'root-ppc64/boot/vmlinu*' kernel
cp: cannot stat 'root-ppc64/boot/vmlinu*': No such file or directory
ERROR: process "/bin/sh -c /linux-image.sh powerpc64" did not complete successfully: exit code: 1"#
        );
        assert_eq!(buildkit_error("#1 0.1 ok\n"), None);
    }
}
