use std::collections::BTreeMap;

use crate::util::{format_repo, pull_image};
use clap::Args;
use cross::shell::MessageInfo;
use cross::{CommandExt, docker};

// Store raw text data in the binary so we don't need a data directory
// when extracting all targets, or running our target info script.
const TARGET_INFO_SCRIPT: &str = include_str!("target_info.sh");

#[derive(Args, Debug)]
pub struct TargetInfo {
    /// If not provided, get info for all targets.
    pub targets: Vec<crate::ImageTarget>,
    /// Get info for these images instead of targets.
    #[clap(long, conflicts_with_all = ["targets", "build"])]
    pub image: Vec<String>,
    /// Image registry.
    #[clap(long, default_value_t = String::from("ghcr.io"))]
    pub registry: String,
    /// Image repository.
    #[clap(long, default_value_t = String::from("cross-rs"))]
    pub repository: String,
    /// Image tag.
    #[clap(long, default_value_t = String::from("main"))]
    pub tag: String,
    /// Build the images with `build-docker-image` and get info from them.
    #[clap(long, conflicts_with_all = ["registry", "repository", "tag"])]
    pub build: bool,
    /// Run `target_info.sh` in the images instead of only reading their labels.
    #[clap(long)]
    pub probe: bool,
    /// Write the versions into the table in README.md.
    #[clap(long, conflicts_with = "image")]
    pub update_readme: bool,
    /// Container engine (such as docker or podman).
    #[clap(long)]
    pub engine: Option<String>,
}

pub fn parse_versions(output: &str) -> cross::Result<BTreeMap<String, String>> {
    output
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            l.split_once('=')
                .map(|(tool, version)| (tool.to_owned(), version.to_owned()))
                .ok_or_else(|| eyre::eyre!("unexpected line in `target_info.sh` output: `{l}`"))
        })
        .collect()
}

struct ImageMetadata {
    labels: BTreeMap<String, String>,
    platform: String,
}

impl ImageMetadata {
    fn from_config(
        labels: Option<&serde_json::Value>,
        os: Option<&serde_json::Value>,
        architecture: Option<&serde_json::Value>,
        variant: Option<&serde_json::Value>,
    ) -> cross::Result<Self> {
        let labels = labels
            .and_then(|v| v.as_object())
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect();
        let (Some(os), Some(architecture)) = (
            os.and_then(|v| v.as_str()),
            architecture.and_then(|v| v.as_str()),
        ) else {
            eyre::bail!("image config has no os or architecture");
        };
        let platform = match variant.and_then(|v| v.as_str()) {
            Some(variant) => format!("{os}/{architecture}/{variant}"),
            None => format!("{os}/{architecture}"),
        };
        Ok(ImageMetadata { labels, platform })
    }
}

fn local_metadata(
    engine: &docker::Engine,
    image: &str,
    msg_info: &mut MessageInfo,
) -> cross::Result<ImageMetadata> {
    let out = engine
        .command()
        .args(["image", "inspect", image, "--format", "{{json .}}"])
        .run_and_get_stdout(msg_info)?;
    let json: serde_json::Value = serde_json::from_str(&out)?;
    ImageMetadata::from_config(
        json.pointer("/Config/Labels"),
        json.get("Os"),
        json.get("Architecture"),
        json.get("Variant"),
    )
}

fn registry_metadata(
    engine: &docker::Engine,
    image: &str,
    msg_info: &mut MessageInfo,
) -> cross::Result<ImageMetadata> {
    let out = engine
        .command()
        .args(["buildx", "imagetools", "inspect", image])
        .args(["--format", "{{json .Image}}"])
        .run_and_get_stdout(msg_info)?;
    let json: serde_json::Value = serde_json::from_str(&out)?;
    let config = if json.get("config").is_some() {
        &json
    } else {
        let default = docker::ImagePlatform::DEFAULT.docker_platform();
        json.get(&default)
            .or_else(|| json.as_object().and_then(|o| o.values().next()))
            .ok_or_else(|| eyre::eyre!("no image config found for `{image}`"))?
    };
    ImageMetadata::from_config(
        config.pointer("/config/Labels"),
        config.get("os"),
        config.get("architecture"),
        config.get("variant"),
    )
}

fn probe_image(
    engine: &docker::Engine,
    image: &str,
    platform: &str,
    target: &str,
    msg_info: &mut MessageInfo,
) -> cross::Result<BTreeMap<String, String>> {
    let mut command = engine.command();
    command.args(["run", "--rm", "--platform", platform]);
    command.args(["-e", &format!("TARGET={target}")]);
    if msg_info.is_verbose() {
        command.args(["-e", "VERBOSE=1"]);
    }
    command.arg(image);
    command.args(["bash", "-c", TARGET_INFO_SCRIPT]);
    parse_versions(&command.run_and_get_stdout(msg_info)?)
}

fn image_info(
    engine: &docker::Engine,
    image: &str,
    local: bool,
    probe: bool,
    msg_info: &mut MessageInfo,
) -> cross::Result<Option<BTreeMap<String, String>>> {
    let (ImageMetadata { labels, platform }, local) = if local {
        (local_metadata(engine, image, msg_info)?, true)
    } else {
        match registry_metadata(engine, image, msg_info) {
            Ok(metadata) => (metadata, false),
            Err(e) => (
                local_metadata(engine, image, msg_info).map_err(|_| e)?,
                true,
            ),
        }
    };
    let prefix = format!("{}.version.", cross::CROSS_LABEL_DOMAIN);
    let labelled: BTreeMap<&str, &str> = labels
        .iter()
        .filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?, v.as_str())))
        .collect();

    msg_info.print(image)?;
    if probe {
        let target_label = format!("{}.for-cross-target", cross::CROSS_LABEL_DOMAIN);
        let target = labels
            .get(&target_label)
            .ok_or_else(|| eyre::eyre!("`{image}` has no `{target_label}` label"))?;
        if !local {
            pull_image(engine, image, &platform, msg_info)?;
        }
        let probed = probe_image(engine, image, &platform, target, msg_info)?;
        for (tool, version) in &probed {
            match labelled.get(tool.as_str()) {
                Some(label) if label != version => {
                    msg_info.print(format_args!("  {tool} = {version} (label says {label})"))?
                }
                None if !labelled.is_empty() => {
                    msg_info.print(format_args!("  {tool} = {version} (no label)"))?
                }
                _ => msg_info.print(format_args!("  {tool} = {version}"))?,
            }
        }
        for (tool, label) in &labelled {
            if !probed.contains_key(*tool) {
                msg_info.print(format_args!("  {tool}: not found (label says {label})"))?;
            }
        }
        Ok(Some(probed))
    } else if labelled.is_empty() {
        msg_info.print("  no version labels, use `--probe` to check the image itself")?;
        Ok(None)
    } else {
        for (tool, version) in &labelled {
            msg_info.print(format_args!("  {tool} = {version}"))?;
        }
        Ok(Some(
            labelled
                .into_iter()
                .map(|(tool, version)| (tool.to_owned(), version.to_owned()))
                .collect(),
        ))
    }
}

pub fn target_info(
    TargetInfo {
        mut targets,
        image: images,
        registry,
        repository,
        tag,
        build,
        probe,
        update_readme,
        ..
    }: TargetInfo,
    engine: &docker::Engine,
    msg_info: &mut MessageInfo,
) -> cross::Result<()> {
    if !images.is_empty() {
        for image in images {
            image_info(engine, &image, false, probe, msg_info)?;
        }
        return Ok(());
    }

    if targets.is_empty() {
        targets = crate::util::get_matrix()
            .iter()
            .filter(|t| !t.disabled && !t.special)
            .map(|t| t.to_image_target())
            .filter(|t| t.has_ci_image())
            .collect();
    }

    let mut rows = BTreeMap::new();
    for target in targets {
        let (image, local) = if build {
            (
                crate::build_docker_image::build_local(&target, engine, msg_info)?,
                true,
            )
        } else {
            (
                target.image_name(&format_repo(&registry, &repository), &tag),
                tag.starts_with("local"),
            )
        };
        if let Some(versions) = image_info(engine, &image, local, probe, msg_info)? {
            rows.insert(target, versions);
        }
    }

    if update_readme {
        crate::readme::update_versions(&rows)?;
    }

    Ok(())
}
