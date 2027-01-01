use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use crate::cli::Args;
use crate::errors::*;
use crate::extensions::CommandExt;
use crate::shell::{self, MessageInfo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subcommand {
    Build,
    Check,
    Doc,
    Run,
    Rustdoc,
    Rustc,
    Test,
    Bench,
    Clippy,
    Metadata,
    List,
    Clean,
    Other(String),
}

impl Subcommand {
    #[must_use]
    pub fn needs_docker(self, is_remote: bool) -> bool {
        match self {
            Subcommand::Other(_) | Subcommand::List => false,
            Subcommand::Clean if !is_remote => false,
            _ => true,
        }
    }

    #[must_use]
    pub fn needs_host(self, is_remote: bool) -> bool {
        self == Subcommand::Clean && is_remote
    }

    #[must_use]
    pub fn needs_target_in_command(self) -> bool {
        !matches!(self, Subcommand::Metadata)
    }
}

impl From<&str> for Subcommand {
    fn from(s: &str) -> Subcommand {
        match s {
            "b" | "build" => Subcommand::Build,
            "c" | "check" => Subcommand::Check,
            "clean" => Subcommand::Clean,
            "doc" => Subcommand::Doc,
            "r" | "run" => Subcommand::Run,
            "rustc" => Subcommand::Rustc,
            "rustdoc" => Subcommand::Rustdoc,
            "t" | "test" => Subcommand::Test,
            "bench" => Subcommand::Bench,
            "clippy" => Subcommand::Clippy,
            "metadata" => Subcommand::Metadata,
            "--list" => Subcommand::List,
            command => Subcommand::Other(command.to_owned()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CargoMetadataRaw {
    pub workspace_root: PathBuf,
    pub target_directory: PathBuf,
    pub packages: Vec<Package>,
    pub workspace_members: Vec<String>,
    pub resolve: Option<Resolve>,
    pub metadata: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Debug)]
pub struct CargoMetadata {
    pub workspace_root: PathBuf,
    pub target_directory: PathBuf,
    pub packages: Vec<Package>,
    pub workspace_members: Vec<String>,
    pub resolve: Option<Resolve>,
    pub metadata: Option<Box<serde_json::value::RawValue>>,
    pub path_dependencies: Vec<PathBuf>,
}

impl CargoMetadata {
    #[cfg(feature = "dev")]
    #[must_use]
    pub fn get_package(&self, package: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.name == package)
    }
}

#[derive(Debug, Deserialize)]
pub struct Package {
    pub id: String,
    pub name: String,
    pub manifest_path: PathBuf,
    pub source: Option<String>,
    pub version: String,
    pub license: Option<String>,
    pub metadata: Option<Box<serde_json::value::RawValue>>,
}

impl Package {
    /// Runs cargo manifest and returns the absolute path to the workspace root
    /// The manifest path's parent directory is the same as the workspace root if the package is not contained within a workspace
    fn get_workspace_root(&self, msg_info: &mut MessageInfo) -> Option<Result<PathBuf>> {
        // When source is none, this package is a path dependency or a workspace member
        if self.source.is_none() {
            // The only info we're getting from this is the workspace root, which isn't changed by anything, except
            // which manifest_path we're reading, of course. Hence most of this being empty
            let args = Args {
                cargo_args: vec![],
                rest_args: vec![],
                subcommand: None,
                channel: None,
                target: None,
                features: vec![],
                target_dir: None,
                manifest_path: Some(self.manifest_path.clone()),
                version: false,
                verbose: 0,
                quiet: true,
                color: None,
            };

            let metadata_raw = cargo_metadata_with_args_raw(None, Some(&args), msg_info);

            match metadata_raw {
                Ok(metadata_raw) => metadata_raw.map(|m| Ok(m.workspace_root)),
                Err(err) => Some(Err(err)),
            }
        } else {
            None
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Resolve {
    pub nodes: Vec<ResolveNode>,
    pub root: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ResolveNode {
    pub id: String,
    pub dependencies: Vec<String>,
    pub deps: Option<Box<serde_json::value::RawValue>>,
    pub features: Option<Box<serde_json::value::RawValue>>,
}

/*
// Here in case we want them later
#[derive(Debug, Deserialize)]
pub struct ResolveNodeDependency {
    pub name: String,
    pub pkg: String,
    pub dep_kinds: Vec<ResolveNodeDependencyKind>,
}

#[derive(Debug, Deserialize)]
pub struct ResolveNodeDependencyKind {
    pub kind: Option<String>,
    pub target: Option<String>,
}
*/

#[must_use]
pub fn cargo_command() -> Command {
    Command::new("cargo")
}

/// Cargo metadata with specific invocation
fn cargo_metadata_with_args_raw(
    cd: Option<&Path>,
    args: Option<&Args>,
    msg_info: &mut MessageInfo,
) -> Result<Option<CargoMetadataRaw>> {
    let metadata_command = |host_toolchain: bool| {
        let mut command = cargo_command();
        if host_toolchain {
            crate::rustc::host_toolchain(&mut command);
        } else if let Some(channel) = args.and_then(|x| x.channel.as_deref()) {
            command.arg(format!("+{channel}"));
        }
        command.arg("metadata").args(["--format-version", "1"]);
        if let Some(cd) = cd {
            command.current_dir(cd);
        }
        if let Some(config) = args {
            if let Some(ref manifest_path) = config.manifest_path {
                command.args(["--manifest-path".as_ref(), manifest_path.as_os_str()]);
            }
        } else {
            command.arg("--no-deps");
        }
        if let Some(target) = args.and_then(|a| a.target.as_ref()) {
            command.args(["--filter-platform", target.triple()]);
        }
        if let Some(features) = args.map(|a| &a.features).filter(|v| !v.is_empty()) {
            command.args([String::from("--features"), features.join(",")]);
        }
        command
    };
    let mut output = metadata_command(false).run_and_get_output(msg_info)?;
    // a custom toolchain may not run on the host, see `host_toolchain`. it's tried first,
    // since a newer cargo can write a lockfile the custom toolchain can't read
    if !output.status.success() && crate::config::Config::new(None).custom_toolchain() {
        output = metadata_command(true).run_and_get_output(msg_info)?;
    }
    if !output.status.success() {
        msg_info.warn("unable to get metadata for package")?;
        let indented = shell::indent(&String::from_utf8(output.stderr)?, shell::default_ident());
        msg_info.debug(indented)?;
        return Ok(None);
    }
    let manifest: Option<CargoMetadataRaw> = serde_json::from_slice(&output.stdout)?;
    manifest
        .map(|m| -> Result<_> {
            Ok(CargoMetadataRaw {
                target_directory: args
                    .and_then(|a| a.target_dir.clone())
                    .unwrap_or(m.target_directory),
                ..m
            })
        })
        .transpose()
}

/// Cargo metadata with specific invocation, automatically resolving dependency paths, taking platform filters into account
pub fn cargo_metadata_with_args(
    cd: Option<&Path>,
    args: Option<&Args>,
    msg_info: &mut MessageInfo,
) -> Result<Option<CargoMetadata>> {
    let Some(metadata_raw) = cargo_metadata_with_args_raw(cd, args, msg_info)? else {
        return Ok(None);
    };

    let CargoMetadataRaw {
        workspace_root,
        target_directory,
        packages,
        workspace_members,
        resolve,
        metadata,
    } = metadata_raw;

    let path_dependencies = if let Some(resolve) = &resolve {
        // The resolve graph's connections are filtered by --platform-filter, but the nodes themselves aren't
        // So we still have to follow all the connections ourselves to discover the dependencies that are actually getting used

        // Seed with workspace member IDs
        let mut unvisited_ids: Vec<&str> = workspace_members.iter().map(|id| id.as_str()).collect();
        let mut dependency_ids = HashSet::new();

        // Walk through node dependencies until there's nothing left
        while let Some(unvisited_id) = unvisited_ids.pop() {
            let Some(node) = resolve.nodes.iter().find(|n| n.id == unvisited_id) else {
                msg_info.warn(format!(
                    "unable to find resolve node for package id {unvisited_id}"
                ))?;
                continue;
            };

            let node_deps = node.dependencies.iter().map(|id| id.as_str());

            dependency_ids.extend(node_deps.clone());
            unvisited_ids.extend(node_deps);
        }

        let non_workspace_dependencies = dependency_ids.iter().filter_map(|id| {
            if workspace_members.iter().any(|m| m == id) {
                return None;
            }

            packages.iter().find(|p| &p.id == id)
        });

        // Filter out redundant path dependencies

        // For example, in a situation where we rely on this:
        //
        //     /home/user/projects/workspace/member
        //
        // which in turn relies on
        //
        //     /home/user/projects/workspace/non-member
        //
        // We would get these path dependencies:
        //
        //     /home/user/projects/workspace
        //     /home/user/projects/workspace/non-member
        //
        // But non-member is already covered by its parent mount point,
        // so we filter to this:
        //
        //     /home/user/projects/workspace

        let mut unfiltered_path_dependencies: Vec<PathBuf> = non_workspace_dependencies
            .filter_map(|p| p.get_workspace_root(msg_info))
            .collect::<Result<_>>()?;

        unfiltered_path_dependencies.sort_by_key(|a| a.as_os_str().len());

        let mut path_dependencies: Vec<PathBuf> = Vec::new();

        for path in unfiltered_path_dependencies {
            // TODO: We currently create a docker mount for the workspace that's getting compiled, and, separately,
            //       mounts for each of the dependencies that get collected here.
            //       Perhaps change it so that the mounts are somewhat workspace-agnostic?
            //       In the meantime, we can exclude the workspace from the dependency paths we return
            //       so we don't get redundant/colliding mounts
            // SEE:  src/docker/shared.rs: `PackageDirectories`
            //       src/docker/local.rs : `find_mount_path ... host_root`
            //       src/docker/remote.rs: `rel_mount_root`
            if path.starts_with(&workspace_root) {
                continue;
            }

            if path_dependencies
                .iter()
                .any(|existing| path.starts_with(existing))
            {
                continue;
            }

            path_dependencies.push(path);
        }

        path_dependencies
    } else {
        Vec::new()
    };

    Ok(Some(CargoMetadata {
        workspace_root,
        target_directory,
        packages,
        workspace_members,
        resolve,
        metadata,
        path_dependencies,
    }))
}

/// Pass-through mode
pub fn run(args: &[String], msg_info: &mut MessageInfo) -> Result<ExitStatus> {
    cargo_command()
        .args(args)
        .run_and_get_status(msg_info, false)
}

/// run cargo and get the output, does not check the exit status
pub fn run_and_get_output(
    args: &[String],
    msg_info: &mut MessageInfo,
) -> Result<std::process::Output> {
    cargo_command().args(args).run_and_get_output(msg_info)
}
