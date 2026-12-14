use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::{env, fs, time};

use eyre::Context;
use is_terminal::IsTerminal;
use serde::Deserialize;

use super::docker_ignore::DockerIgnore;
use super::engine::Engine;
use super::shared::*;
use crate::TargetTriple;
use crate::config::bool_from_envvar;
use crate::errors::Result;
use crate::extensions::{CommandExt, Stream};
use crate::file::{self, PathExt, ToUtf8};
use crate::rustc::{self, QualifiedToolchain, VersionMetaExt};
use crate::shell::MessageInfo;
use crate::temp;

// prevent further commands from running if we handled
// a signal earlier, and the volume is exited.
// this isn't required, but avoids unnecessary
// commands while the container is cleaning up.
macro_rules! bail_container_exited {
    () => {{
        if !ChildContainer::exists_static() {
            eyre::bail!("container already exited due to signal");
        }
    }};
}

#[track_caller]
fn subcommand_or_exit(engine: &Engine, cmd: &str) -> Result<Command> {
    bail_container_exited!();
    Ok(engine.subcommand(cmd))
}

pub fn posix_parent(path: &str) -> Option<&str> {
    Path::new(path).parent()?.to_str()
}

impl ContainerDataVolume<'_, '_, '_> {
    // NOTE: `reldir` should be a relative POSIX path to the root directory
    // on windows, this should be something like `mnt/c`. that is, all paths
    // inside the container should not have the mount prefix.
    #[track_caller]
    fn create_dir(
        &self,
        reldir: &str,
        mount_prefix: &str,
        msg_info: &mut MessageInfo,
    ) -> Result<ExitStatus> {
        // make our parent directory if needed
        subcommand_or_exit(self.engine, "exec")?
            .arg(self.container)
            .args(["sh", "-c", &format!("mkdir -p '{mount_prefix}/{reldir}'")])
            .run_and_get_status(msg_info, false)
    }

    /// Copy files for a docker volume
    ///
    /// `reldst` has the same caveats as `reldir` in [`Self::create_dir`].
    ///
    /// ## Note
    ///
    /// if copying from a src directory to dst directory with docker, to
    /// copy the contents from `src` into `dst`, `src` must end with `/.`
    #[track_caller]
    fn copy_files(
        &self,
        src: &Path,
        reldst: &str,
        mount_prefix: &str,
        msg_info: &mut MessageInfo,
    ) -> Result<ExitStatus> {
        if let Some((_, rel)) = reldst.rsplit_once('/') {
            if msg_info.cross_debug
                && src.is_dir()
                && !src.to_string_lossy().ends_with("/.")
                && rel
                    == src
                        .file_name()
                        .expect("filename should be defined as we are a directory")
            {
                msg_info.warn(format_args!(
                    "source is pointing to a directory instead of its contents: {} -> {}\nThis might be a bug. {}",
                    src.as_posix_relative()?,
                    reldst,
                    std::panic::Location::caller()
                ))?;
            }
        }
        subcommand_or_exit(self.engine, "cp")?
            .arg("-a")
            .arg(src.to_utf8()?)
            .arg(format!("{}:{mount_prefix}/{reldst}", self.container))
            .run_and_get_status(msg_info, false)
    }

    /// copy files for a docker volume, does not include cache directories
    ///
    /// ## Note
    ///
    /// if copying from a src directory to dst directory with docker, to
    /// copy the contents from `src` into `dst`, `src` must end with `/.`
    /// copy files for a docker volume, filtering out cache directories and dockerignore
    #[allow(clippy::too_many_arguments)]
    #[track_caller]
    fn copy_files_filtered(
        &self,
        src: &Path,
        reldst: &str,
        mount_prefix: &str,
        copy_symlinks: bool,
        copy_cache: bool,
        dockerignore: &DockerIgnore,
        msg_info: &mut MessageInfo,
    ) -> Result<ExitStatus> {
        if dockerignore.is_empty() && copy_cache {
            return self.copy_files(&src.join("."), reldst, mount_prefix, msg_info);
        }

        // SAFETY: safe, single-threaded execution.
        let tempdir = unsafe { temp::TempDir::new()? };
        let temppath = tempdir.path();
        let had_symlinks = copy_dir_with_rel(
            src,
            src,
            temppath,
            copy_symlinks,
            0,
            |e, _, rel_path, is_dir| {
                (!copy_cache && is_cachedir(e))
                    || if is_dir {
                        dockerignore.is_dir_ignored(rel_path)
                    } else {
                        dockerignore.is_ignored(rel_path, false)
                    }
            },
        )?;
        warn_symlinks(had_symlinks, msg_info)?;
        self.copy_files(&temppath.join("."), reldst, mount_prefix, msg_info)
    }

    // copy files for a docker volume, for remote host support
    // provides a list of files relative to src.
    #[track_caller]
    fn copy_file_list(
        &self,
        src: &Path,
        reldst: &str,
        mount_prefix: &str,
        files: &[&str],
        msg_info: &mut MessageInfo,
    ) -> Result<ExitStatus> {
        // SAFETY: safe, single-threaded execution.
        let tempdir = unsafe { temp::TempDir::new()? };
        let temppath = tempdir.path();
        for file in files {
            let src_path = src.join(file);
            let dst_path = temppath.join(file);
            file::create_dir_all(dst_path.parent().expect("must have parent"))?;
            fs::copy(src_path, &dst_path)?;
        }

        self.copy_files(&temppath.join("."), reldst, mount_prefix, msg_info)
    }

    // removed files from a docker volume, for remote host support
    // provides a list of files relative to src.
    #[track_caller]
    fn remove_file_list(
        &self,
        reldst: &str,
        mount_prefix: &str,
        files: &[&str],
        msg_info: &mut MessageInfo,
    ) -> Result<ExitStatus> {
        const PATH: &str = "/tmp/remove_list";
        let mut script = vec![];
        if msg_info.is_verbose() {
            script.push("set -x".to_owned());
        }
        script.push(format!(
            "cat \"{PATH}\" | while read line; do
        rm -f \"${{line}}\"
    done

    rm \"{PATH}\"
    "
        ));

        // SAFETY: safe, single-threaded execution.
        let mut tempfile = unsafe { temp::TempFile::new()? };
        for file in files {
            writeln!(tempfile.file(), "{mount_prefix}/{reldst}/{file}")?;
        }

        // need to avoid having hundreds of files on the command, so
        // just provide a single file name.
        subcommand_or_exit(self.engine, "cp")?
            .arg(tempfile.path())
            .arg(format!("{}:{PATH}", self.container))
            .run_and_get_status(msg_info, true)?;

        subcommand_or_exit(self.engine, "exec")?
            .arg(self.container)
            .args(["sh", "-c", &script.join("\n")])
            .run_and_get_status(msg_info, true)
    }

    #[track_caller]
    fn container_path_exists(
        &self,
        relpath: &str,
        mount_prefix: &str,
        msg_info: &mut MessageInfo,
    ) -> Result<bool> {
        Ok(subcommand_or_exit(self.engine, "exec")?
            .arg(self.container)
            .args([
                "bash",
                "-c",
                &format!("[[ -d '{mount_prefix}/{relpath}' ]]"),
            ])
            .run_and_get_status(msg_info, true)?
            .success())
    }

    #[track_caller]
    pub fn copy_cargo(
        &self,
        mount_prefix: &str,
        copy_registry: bool,
        msg_info: &mut MessageInfo,
    ) -> Result<()> {
        let dirs = &self.toolchain_dirs;
        let reldst = dirs.cargo_mount_path_relative()?;
        let copy_registry =
            env::var("CROSS_REMOTE_COPY_REGISTRY").map_or(copy_registry, |s| bool_from_envvar(&s));

        self.create_dir(&reldst, mount_prefix, msg_info)?;
        if copy_registry {
            self.copy_files(&dirs.cargo().join("."), &reldst, mount_prefix, msg_info)?;
        } else {
            // can copy a limit subset of files: the rest is present.
            for entry in fs::read_dir(dirs.cargo())
                .wrap_err_with(|| format!("when reading directory {:?}", dirs.cargo()))?
            {
                let file = entry?;
                let basename = file
                    .file_name()
                    .to_utf8()
                    .wrap_err_with(|| format!("when reading file {file:?}"))?
                    .to_owned();
                if !basename.starts_with('.') && !matches!(basename.as_ref(), "git" | "registry") {
                    self.copy_files(&file.path(), &reldst, mount_prefix, msg_info)?;
                }
            }
        }

        Ok(())
    }

    // copy over files needed for all targets in the toolchain that should never change
    #[track_caller]
    fn copy_rust_base(&self, mount_prefix: &str, msg_info: &mut MessageInfo) -> Result<()> {
        let dirs = &self.toolchain_dirs;

        // the rust toolchain is quite large, but most of it isn't needed
        // we need the bin, libexec, and etc directories, and part of the lib directory.
        let reldst = dirs.sysroot_mount_path_relative()?;
        let rustlib = "lib/rustlib";
        self.create_dir(&format!("{reldst}/{}", rustlib), mount_prefix, msg_info)?;
        for basename in ["bin", "libexec", "etc"] {
            let file = dirs.get_sysroot().join(basename);
            self.copy_files(&file, &reldst, mount_prefix, msg_info)?;
        }

        // the lib directories are rather large, so we want only a subset.
        // now, we use a temp directory for everything else in the libdir
        // we can pretty safely assume we don't have symlinks here.

        // first, copy the shared libraries inside lib, all except rustlib.
        // SAFETY: safe, single-threaded execution.
        let tempdir = unsafe { temp::TempDir::new()? };
        let temppath = tempdir.path();
        file::create_dir_all(temppath.join(rustlib))?;
        let mut had_symlinks = copy_dir(
            &dirs.get_sysroot().join("lib"),
            &temppath.join("lib"),
            true,
            0,
            |e, d| d == 0 && e.file_name() == "rustlib",
        )?;

        // next, copy the src/etc directories inside rustlib
        had_symlinks |= copy_dir(
            &dirs.get_sysroot().join(rustlib),
            &temppath.join(rustlib),
            true,
            0,
            |e, d| d == 0 && !(e.file_name() == "src" || e.file_name() == "etc"),
        )?;
        self.copy_files(&temppath.join("lib"), &reldst, mount_prefix, msg_info)?;

        warn_symlinks(had_symlinks, msg_info)
    }

    #[track_caller]
    fn copy_rust_manifest(&self, mount_prefix: &str, msg_info: &mut MessageInfo) -> Result<()> {
        let dirs = &self.toolchain_dirs;

        // copy over all the manifest files in rustlib
        // these are small text files containing names/paths to toolchains
        let reldst = dirs.sysroot_mount_path_relative()?;
        let rustlib = "lib/rustlib";

        // SAFETY: safe, single-threaded execution.
        let tempdir = unsafe { temp::TempDir::new()? };
        let temppath = tempdir.path();
        file::create_dir_all(temppath.join(rustlib))?;
        let had_symlinks = copy_dir(
            &dirs.get_sysroot().join(rustlib),
            &temppath.join(rustlib),
            true,
            0,
            |e, d| d != 0 || e.file_type().map_or(true, |t| !t.is_file()),
        )?;
        self.copy_files(&temppath.join("lib"), &reldst, mount_prefix, msg_info)?;

        warn_symlinks(had_symlinks, msg_info)
    }

    // copy over the toolchain for a specific triple
    #[track_caller]
    fn copy_rust_triple(
        &self,
        target_triple: &TargetTriple,
        mount_prefix: &str,
        skip_exists: bool,
        msg_info: &mut MessageInfo,
    ) -> Result<()> {
        let dirs = &self.toolchain_dirs;

        // copy over the files for a specific triple
        let reldst = &dirs.sysroot_mount_path_relative()?;
        let rustlib = "lib/rustlib";
        let reldst_rustlib = format!("{reldst}/{rustlib}");
        let src_toolchain = dirs
            .get_sysroot()
            .join(Path::new(rustlib))
            .join(target_triple.triple());
        let reldst_toolchain = format!("{reldst_rustlib}/{}", target_triple.triple());

        // skip if the toolchain target component already exists. for the host toolchain
        // or the first run of the target toolchain, we know it doesn't exist.
        let mut skip = false;
        if skip_exists {
            skip = self.container_path_exists(&reldst_toolchain, mount_prefix, msg_info)?;
        }
        if !skip {
            self.copy_files(&src_toolchain, &reldst_rustlib, mount_prefix, msg_info)?;
        }
        if !skip && skip_exists {
            // this means we have a persistent data volume and we have a
            // new target, meaning we might have new manifests as well.
            self.copy_rust_manifest(mount_prefix, msg_info)?;
        }

        Ok(())
    }

    #[track_caller]
    pub fn copy_rust(
        &self,
        target_triple: Option<&TargetTriple>,
        mount_prefix: &str,
        msg_info: &mut MessageInfo,
    ) -> Result<()> {
        let dirs = &self.toolchain_dirs;

        self.copy_rust_base(mount_prefix, msg_info)?;
        self.copy_rust_manifest(mount_prefix, msg_info)?;
        self.copy_rust_triple(dirs.host_target(), mount_prefix, false, msg_info)?;
        if let Some(target_triple) = target_triple {
            if target_triple.triple() != dirs.host_target().triple() {
                self.copy_rust_triple(target_triple, mount_prefix, false, msg_info)?;
            }
        }

        Ok(())
    }

    #[track_caller]
    fn copy_mount(
        &self,
        src: &Path,
        reldst: &str,
        mount_prefix: &str,
        volume: &VolumeId,
        copy_cache: bool,
        msg_info: &mut MessageInfo,
    ) -> Result<()> {
        let dockerignore = DockerIgnore::from_dir(src, self.engine.kind, msg_info)?;
        let copy_all = |info: &mut MessageInfo| {
            self.copy_files_filtered(
                src,
                reldst,
                mount_prefix,
                true,
                copy_cache,
                &dockerignore,
                info,
            )
        };
        match volume {
            VolumeId::Keep(_) => {
                let parent = temp::dir()?;
                file::create_dir_all(&parent)?;

                let toolchain = &self.toolchain_dirs.toolchain();
                let filename = toolchain.unique_mount_identifier(src)?;
                let fingerprint = parent.join(filename);
                let current = Fingerprint::read_dir(src, copy_cache, &dockerignore)?;
                // need to check if the container path exists, otherwise we might
                // have stale data: the persistent volume was deleted & recreated.
                if fingerprint.exists()
                    && self.container_path_exists(reldst, mount_prefix, msg_info)?
                {
                    let previous = Fingerprint::read_file(&fingerprint)?;
                    let (to_copy, to_remove) = previous.difference(&current);
                    if !to_copy.is_empty() {
                        self.copy_file_list(src, reldst, mount_prefix, &to_copy, msg_info)?;
                    }
                    if !to_remove.is_empty() {
                        self.remove_file_list(reldst, mount_prefix, &to_remove, msg_info)?;
                    }

                    // write fingerprint afterwards, in case any failure so we
                    // ensure any changes will be made on subsequent runs
                    current.write_file(&fingerprint)?;
                } else {
                    current.write_file(&fingerprint)?;
                    copy_all(msg_info)?;
                }
            }
            VolumeId::Discard => {
                copy_all(msg_info)?;
            }
        }

        Ok(())
    }
}

fn is_cachedir_tag(path: &Path) -> Result<bool> {
    let mut buffer = [b'0'; 43];
    let mut file = fs::OpenOptions::new().read(true).open(path)?;
    file.read_exact(&mut buffer)?;

    Ok(&buffer == b"Signature: 8a477f597d28d172789f06886806bc55")
}

fn is_cachedir(entry: &fs::DirEntry) -> bool {
    // avoid any cached directories when copying
    // see https://bford.info/cachedir/
    if entry.file_type().is_ok_and(|t| t.is_dir()) {
        let path = entry.path().join("CACHEDIR.TAG");
        path.exists() && is_cachedir_tag(&path).unwrap_or(false)
    } else {
        false
    }
}

// iteratively copy a directory into another with relative path information for skip callback
fn copy_dir_with_rel<Skip>(
    root: &Path,
    src: &Path,
    dst: &Path,
    copy_symlinks: bool,
    depth: u32,
    skip: Skip,
) -> Result<bool>
where
    Skip: Copy + Fn(&fs::DirEntry, u32, &str, bool) -> bool,
{
    let mut had_symlinks = false;
    let mut queue = VecDeque::from([(src.to_path_buf(), dst.to_path_buf(), depth)]);

    while let Some((src_dir, dst_dir, depth)) = queue.pop_front() {
        for entry in fs::read_dir(&src_dir)
            .wrap_err_with(|| format!("when reading directory {src_dir:?}"))?
        {
            let file = entry?;
            let src_path = file.path();
            let file_type = file.file_type()?;
            let is_dir = file_type.is_dir();
            let rel_path = src_path
                .strip_prefix(root)
                .wrap_err_with(|| format!("when stripping prefix {root:?} from {src_path:?}"))?
                .as_posix_relative()?;

            if skip(&file, depth, &rel_path, is_dir) {
                continue;
            }

            let dst_path = dst_dir.join(file.file_name());
            if file_type.is_file() {
                fs::copy(&src_path, &dst_path)
                    .wrap_err_with(|| format!("when copying file {src_path:?} -> {dst_path:?}"))?;
            } else if is_dir {
                fs::create_dir(&dst_path).ok();
                queue.push_back((src_path, dst_path, depth + 1));
            } else if file_type.is_symlink() && copy_symlinks {
                had_symlinks = true;
                let link_dst = fs::read_link(&src_path)?;

                #[cfg(target_family = "unix")]
                {
                    std::os::unix::fs::symlink(link_dst, &dst_path)?;
                }

                #[cfg(target_family = "windows")]
                {
                    let link_dst_absolute = if link_dst.is_absolute() {
                        link_dst.clone()
                    } else {
                        // we cannot fail even if the linked to path does not exist.
                        src_dir.join(&link_dst)
                    };
                    if link_dst_absolute.is_dir() {
                        std::os::windows::fs::symlink_dir(link_dst, &dst_path)?;
                    } else {
                        // symlink_file handles everything that isn't a directory
                        std::os::windows::fs::symlink_file(link_dst, &dst_path)?;
                    }
                }
            } else {
                had_symlinks = true;
            }
        }
    }

    Ok(had_symlinks)
}

// iteratively copy a directory into another
fn copy_dir<Skip>(
    src: &Path,
    dst: &Path,
    copy_symlinks: bool,
    depth: u32,
    skip: Skip,
) -> Result<bool>
where
    Skip: Copy + Fn(&fs::DirEntry, u32) -> bool,
{
    copy_dir_with_rel(src, src, dst, copy_symlinks, depth, |e, d, _, _| skip(e, d))
}

fn warn_symlinks(had_symlinks: bool, msg_info: &mut MessageInfo) -> Result<()> {
    if had_symlinks {
        msg_info.warn("copied directory contained symlinks. if the volume the link points to was not mounted, the remote build may fail")
    } else {
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct CargoCompilerArtifact {
    reason: String,
    package_id: String,
    filenames: Vec<String>,
    executable: Option<String>,
}

/// Artifacts of workspace members have `path+file://` package ids,
/// while registry and git dependencies have `registry+`/`git+` ids.
/// Only the former should be copied back to the host.
fn is_workspace_artifact(artifact: &CargoCompilerArtifact) -> bool {
    artifact.package_id.starts_with("path+file://")
}

fn is_intermediate_artifact(path: &str) -> bool {
    path.contains("/deps/") && (path.ends_with("rlib") || path.ends_with("rmeta"))
        || path.ends_with("build-script-build")
}

/// Returns `true` when `line` is one of cargo's `--message-format=json`
/// machine messages. Such lines are needed only for artifact discovery and
/// must be captured silently instead of being printed to the user's stdout.
fn is_cargo_json_message(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line.trim())
        .is_ok_and(|value| value.get("reason").is_some())
}

fn parse_artifact_filenames(json_output: &str) -> Vec<String> {
    let mut filenames = Vec::new();
    for line in json_output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(artifact) = serde_json::from_str::<CargoCompilerArtifact>(line) {
            if artifact.reason == "compiler-artifact" && is_workspace_artifact(&artifact) {
                for f in artifact.filenames {
                    if is_intermediate_artifact(&f) {
                        continue;
                    }
                    if !filenames.contains(&f) {
                        filenames.push(f);
                    }
                }
                // Executables are final products even when cargo places
                // them under `deps/` (e.g. test binaries).
                if let Some(exe) = artifact.executable {
                    if !filenames.contains(&exe) {
                        filenames.push(exe);
                    }
                }
            }
        }
    }
    filenames
}

fn copy_artifacts_from_container(
    engine: &Engine,
    container_id: &str,
    artifact_files: &[String],
    host_target_dir: &Path,
    mount_target_dir: &str,
    msg_info: &mut MessageInfo,
) -> Result<()> {
    for artifact_path in artifact_files {
        let artifact_path = artifact_path.trim();
        if artifact_path.is_empty() {
            continue;
        }

        let relative = if let Some(pos) = artifact_path.find(mount_target_dir) {
            &artifact_path[pos + mount_target_dir.len()..]
        } else {
            msg_info.warn(format_args!(
                "artifact path {artifact_path} does not start with {mount_target_dir}, skipping"
            ))?;
            continue;
        };

        let host_path = host_target_dir.join(relative.trim_start_matches('/'));

        if let Some(parent) = host_path.parent() {
            fs::create_dir_all(parent)?;
        }

        subcommand_or_exit(engine, "cp")?
            .arg(format!("{container_id}:{artifact_path}"))
            .arg(&host_path)
            .run_and_get_status(msg_info, false)?;
    }
    Ok(())
}

#[derive(Debug)]
struct Fingerprint {
    map: BTreeMap<String, time::SystemTime>,
}

impl Fingerprint {
    fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    fn read_file(path: &Path) -> Result<Self> {
        let file = fs::OpenOptions::new().read(true).open(path)?;
        let reader = io::BufReader::new(file);
        let mut map = BTreeMap::new();
        for line in reader.lines() {
            let line = line?;
            let (timestamp, relpath) = line
                .split_once('\t')
                .ok_or_else(|| eyre::eyre!("unable to parse fingerprint line '{line}'"))?;
            let modified = time_from_millis(timestamp.parse::<u64>()?);
            map.insert(relpath.to_owned(), modified);
        }

        Ok(Self { map })
    }

    fn write_file(&self, path: &Path) -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .open(path)?;
        for (relpath, modified) in &self.map {
            let timestamp = time_to_millis(modified)?;
            writeln!(file, "{timestamp}\t{relpath}")?;
        }

        Ok(())
    }

    fn _read_dir(
        &mut self,
        home: &Path,
        path: &Path,
        copy_cache: bool,
        dockerignore: &DockerIgnore,
    ) -> Result<()> {
        let mut queue = VecDeque::from([path.to_path_buf()]);

        while let Some(dir) = queue.pop_front() {
            for entry in fs::read_dir(&dir)? {
                let file = entry?;
                let file_type = file.file_type()?;
                let is_dir = file_type.is_dir();
                let relpath = file.path().strip_prefix(home)?.as_posix_relative()?;
                let ignored = if is_dir {
                    dockerignore.is_dir_ignored(&relpath)
                } else {
                    dockerignore.is_ignored(&relpath, false)
                };
                if ignored {
                    continue;
                }

                // only parse known files types: 0 or 1 of these tests can pass.
                if is_dir {
                    if copy_cache || !is_cachedir(&file) {
                        queue.push_back(dir.join(file.file_name()));
                    }
                } else if file_type.is_file() || file_type.is_symlink() {
                    // we're mounting to the same location, so this should fine
                    // we need to round the modified date to millis.
                    let modified = file.metadata()?.modified()?;
                    let rounded = time_from_millis(time_to_millis(&modified)?);
                    self.map.insert(relpath, rounded);
                }
            }
        }

        Ok(())
    }

    fn read_dir(home: &Path, copy_cache: bool, dockerignore: &DockerIgnore) -> Result<Fingerprint> {
        let mut result = Fingerprint::new();
        result._read_dir(home, home, copy_cache, dockerignore)?;
        Ok(result)
    }

    // returns to_copy (added + modified) and to_remove (removed).
    fn difference<'a, 'b>(&'a self, current: &'b Fingerprint) -> (Vec<&'b str>, Vec<&'a str>) {
        let to_copy: Vec<&str> = current
            .map
            .iter()
            .filter(|(k, v1)| self.map.get(*k).is_none_or(|v2| v1 != &v2))
            .map(|(k, _)| k.as_str())
            .collect();
        let to_remove: Vec<&str> = self
            .map
            .iter()
            .filter(|(k, _)| !current.map.contains_key(*k))
            .map(|(k, _)| k.as_str())
            .collect();
        (to_copy, to_remove)
    }
}

impl QualifiedToolchain {
    pub fn unique_toolchain_identifier(&self) -> Result<String> {
        // try to get the commit hash for the currently toolchain, if possible
        // if not, get the default rustc and use the path hash for uniqueness
        let commit_hash = if let Some(version) = self.rustc_version_string()? {
            rustc::hash_from_version_string(&version, 1)
        } else {
            rustc::version_meta()?.commit_hash()
        };

        let toolchain_name = self
            .get_sysroot()
            .file_name()
            .expect("should be able to get toolchain name")
            .to_utf8()?;
        let toolchain_hash = path_hash(self.get_sysroot(), PATH_HASH_SHORT)?;
        Ok(format!(
            "{VOLUME_PREFIX}{toolchain_name}-{toolchain_hash}-{commit_hash}"
        ))
    }

    // unique identifier for a given container. allows the ID to
    // be generated outside a rust package and run multiple times.
    pub fn unique_container_identifier(&self, triple: &TargetTriple) -> Result<String> {
        let toolchain_id = self.unique_toolchain_identifier()?;
        let cwd_path = path_hash(&env::current_dir()?, PATH_HASH_SHORT)?;
        let system_time = now_as_millis()?;
        Ok(format!("{toolchain_id}-{triple}-{cwd_path}-{system_time}"))
    }

    // unique identifier for a given mounted volume
    pub fn unique_mount_identifier(&self, path: &Path) -> Result<String> {
        let toolchain_id = self.unique_toolchain_identifier()?;
        let mount_hash = path_hash(path, PATH_HASH_UNIQUE)?;
        Ok(format!("{toolchain_id}-{mount_hash}"))
    }
}

pub(crate) fn run(
    options: DockerOptions,
    paths: DockerPaths,
    args: &[String],
    subcommand: Option<crate::Subcommand>,
    msg_info: &mut MessageInfo,
) -> Result<Option<ExitStatus>> {
    let engine = &options.engine;
    let target = &options.target;
    let toolchain_dirs = paths.directories.toolchain_directories();
    let package_dirs = paths.directories.package_directories();

    let mount_prefix = MOUNT_PREFIX;

    if options.in_docker() {
        msg_info.warn("remote and docker-in-docker are unlikely to work together when using cross. remote cross uses data volumes, so docker-in-docker should not be required.")?;
    }

    // the logic is broken into the following steps
    // 1. get our unique identifiers and cleanup from a previous run.
    // 2. if not using persistent volumes, create a data volume
    // 3. start our container with the mounted data volume and all envvars
    // 4. copy data into the data volume
    //      with persistent data volumes, copy just copy crate data and
    //      if not present, the toolchain for the current target.
    //      otherwise, copy the entire toolchain, cargo, and crate data
    //      if `CROSS_REMOTE_COPY_CACHE`, copy over the target dir as well
    // 5. create symlinks for all mounted data
    //      ensure the paths are the same as local cross
    // 6. execute our cargo command inside the container
    // 7. copy data from target dir back to host
    // 8. stop container and delete data volume
    //
    // we use structs that wrap the resources to ensure they're dropped
    // in the correct order even on error, to ensure safe cleanup

    // 1. get our unique identifiers and cleanup from a previous run.
    // this can happen if we didn't gracefully exit before
    // note that since we use `docker run --rm`, it's very
    // unlikely the container state existed before.
    let toolchain_id = toolchain_dirs.unique_toolchain_identifier()?;
    let container_id = toolchain_dirs.unique_container_identifier(target.target())?;
    let volume = {
        let existing = DockerVolume::existing(engine, toolchain_dirs.toolchain(), msg_info)?;
        if existing.iter().any(|v| v == &toolchain_id) {
            VolumeId::Keep(toolchain_id)
        } else {
            let partial = format!("{VOLUME_PREFIX}{}", toolchain_dirs.toolchain());
            if existing.iter().any(|v| v.starts_with(&partial)) {
                msg_info.warn(format_args!(
                    "a persistent volume does not exists for `{0}`, but there is a volume for a different version.\n > Create a new volume with `cross-util volumes create --toolchain {0}`",
                    toolchain_dirs.toolchain()
                ))?;
            }
            VolumeId::Discard
        }
    };

    let container = DockerContainer::new(engine, &container_id);
    let state = container.state(msg_info)?;
    if !state.is_stopped() {
        msg_info.warn(format_args!("container {container_id} was running."))?;
        container.stop_default(msg_info)?;
    }
    if state.exists() {
        msg_info.warn(format_args!("container {container_id} was exited."))?;
        container.remove(msg_info)?;
    }

    // 2. create our volume to copy all our data over to
    // we actually use an anonymous volume, so it's auto-cleaned up,
    // if we're using a discarded volume.

    // 3. create our start container command here
    let mut docker = engine.subcommand("run");
    docker.add_userns();
    options
        .image
        .platform
        .specify_platform(&options.engine, &mut docker);
    docker.add_container_opts(msg_info)?;
    docker.args(["--name", &container_id]);
    docker.arg("--rm");
    docker.args(["-v", &volume.mount(mount_prefix)]);

    let mut volumes = vec![];
    docker
        .add_mounts(
            &options,
            &paths,
            |_, _, _| Ok(()),
            |(src, dst)| volumes.push((src, dst)),
            msg_info,
        )
        .wrap_err("could not determine mount points")?;

    docker
        .add_seccomp(engine.kind, target, &paths.metadata)
        .wrap_err("when copying seccomp profile")?;

    // Prevent `bin` from being mounted inside the Docker container.
    docker.args(["-v", &format!("{mount_prefix}/cargo/bin")]);

    // When running inside NixOS or using Nix packaging we need to add the Nix
    // Store to the running container so it can load the needed binaries.
    if let Some(nix_store) = toolchain_dirs.nix_store() {
        let nix_string = nix_store.to_utf8()?;
        volumes.push((nix_string.to_owned(), nix_string.to_owned()));
    }

    docker.arg("-d");
    let is_tty =
        io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal();
    if is_tty {
        docker.arg("-t");
    }

    let mut image_name = options.image.name.clone();

    if options.needs_custom_image() {
        image_name = options
            .custom_image_build(&paths, msg_info)
            .wrap_err("when building custom image")?;
    }

    docker.arg(&image_name);

    if !is_tty {
        // ensure the process never exits until we stop it
        // we only need this infinite loop if we don't allocate
        // a TTY. this has a few issues though: now, the
        // container no longer responds to signals, so the
        // container will need to be sig-killed.
        docker.args(["sh", "-c", "sleep infinity"]);
    }

    // store first, since failing to non-existing container is fine
    ChildContainer::create(engine.clone(), container_id.clone())?;
    docker.run_and_get_status(msg_info, true)?;

    // 4. copy all mounted volumes over
    let data_volume = ContainerDataVolume::new(engine, &container_id, toolchain_dirs);
    let copy_cache = env::var("CROSS_REMOTE_COPY_CACHE")
        .map(|s| bool_from_envvar(&s))
        .unwrap_or_default();
    let copy = |src, reldst: &str, info: &mut MessageInfo| {
        data_volume.copy_mount(src, reldst, mount_prefix, &volume, copy_cache, info)
    };
    if let VolumeId::Discard = volume {
        data_volume
            .copy_cargo(mount_prefix, false, msg_info)
            .wrap_err("when copying cargo")?;
        data_volume
            .copy_rust(Some(target.target()), mount_prefix, msg_info)
            .wrap_err("when copying rust")?;
    } else {
        // need to copy over the target triple if it hasn't been previously copied
        data_volume
            .copy_rust_triple(target.target(), mount_prefix, true, msg_info)
            .wrap_err("when copying rust target files")?;
    }
    // cannot panic: absolute unix path, must have root
    let rel_mount_root = package_dirs
        .mount_root()
        .strip_prefix('/')
        .expect("mount root should be absolute");
    if !rel_mount_root.is_empty() {
        data_volume
            .create_dir(
                posix_parent(rel_mount_root).expect("mount root should have a parent directory"),
                mount_prefix,
                msg_info,
            )
            .wrap_err("when creating mount root")?;
    }
    copy(package_dirs.host_root(), rel_mount_root, msg_info).wrap_err("when copying project")?;
    let sysroot = toolchain_dirs.get_sysroot().to_owned();
    let mut copied = vec![
        (
            toolchain_dirs.cargo(),
            toolchain_dirs.cargo_mount_path_relative()?,
        ),
        (&sysroot, toolchain_dirs.sysroot_mount_path_relative()?),
        (package_dirs.host_root(), rel_mount_root.to_owned()),
    ];
    let mut to_symlink = vec![];
    let target_dir = file::canonicalize(package_dirs.target())?;
    let target_dir = if let Ok(relpath) = target_dir.strip_prefix(package_dirs.host_root()) {
        relpath.as_posix_relative()?
    } else {
        // outside project, need to copy the target data over
        // only do if we're copying over cached files.
        let target_dir = "target".to_owned();
        if copy_cache {
            copy(package_dirs.target(), &target_dir, msg_info)?;
        } else {
            data_volume.create_dir(&target_dir, mount_prefix, msg_info)?;
        }

        copied.push((package_dirs.target(), target_dir.clone()));
        target_dir
    };
    for (src, dst) in &volumes {
        let src: &Path = src.as_ref();
        if let Some((psrc, pdst)) = copied.iter().find(|(p, _)| src.starts_with(p)) {
            // path has already been copied over
            let relpath = src
                .strip_prefix(psrc)
                .expect("source should start with prefix")
                .as_posix_relative()?;
            to_symlink.push((format!("{pdst}/{relpath}"), dst));
        } else {
            let reldst = dst
                .strip_prefix('/')
                .expect("destination should be absolute");
            if !reldst.is_empty() {
                data_volume.create_dir(
                    posix_parent(reldst).expect("destination should have a parent directory"),
                    mount_prefix,
                    msg_info,
                )?;
            }
            copy(src, reldst, msg_info)?;
        }
    }

    let skip_artifacts = env::var("CROSS_REMOTE_SKIP_BUILD_ARTIFACTS")
        .map(|s| bool_from_envvar(&s))
        .unwrap_or_default();
    // Copy the full target directory back to the host instead of only the
    // compiler artifacts, e.g. when build scripts emit files (OUT_DIR
    // contents, generated code) that must be available on the host.
    let copy_full_target_dir = env::var("CROSS_REMOTE_COPY_FULL_TARGET_DIR")
        .map(|s| bool_from_envvar(&s))
        .unwrap_or_default();

    let mut cmd = options.command_variant.safe_command();

    if msg_info.should_fail() {
        return Ok(None);
    }

    let produces_artifacts = matches!(
        subcommand,
        Some(crate::Subcommand::Build)
            | Some(crate::Subcommand::Run)
            | Some(crate::Subcommand::Test)
            | Some(crate::Subcommand::Bench)
            | Some(crate::Subcommand::Rustc)
    );

    if !options.command_variant.is_shell() {
        let mut final_args = vec![];
        let mut iter = args.iter().cloned();
        let mut has_target_dir = false;
        while let Some(arg) = iter.next() {
            if arg == "--target-dir" {
                has_target_dir = true;
                final_args.push(arg);
                if iter.next().is_some() {
                    final_args.push(target_dir.clone());
                }
            } else if arg.starts_with("--target-dir=") {
                has_target_dir = true;
                if arg.split_once('=').is_some() {
                    final_args.push(format!("--target-dir={target_dir}"));
                }
            } else {
                final_args.push(arg);
            }
        }
        if !has_target_dir && subcommand.is_none_or(|s| s.needs_target_in_command()) {
            final_args.push("--target-dir".to_owned());
            final_args.push(target_dir.clone());
        }

        if produces_artifacts && !skip_artifacts && !copy_full_target_dir {
            final_args.push("--message-format=json".to_owned());
        }

        cmd.args(final_args);
    } else {
        cmd.args(args);
        if produces_artifacts && !skip_artifacts && !copy_full_target_dir {
            cmd.arg(&"--message-format=json".to_owned());
        }
    }

    // 5. create symlinks for copied data
    let mut symlink = vec!["set -e pipefail".to_owned()];
    if msg_info.is_verbose() {
        symlink.push("set -x".to_owned());
    }
    symlink.push(format!(
        "chown -R {uid}:{gid} {mount_prefix}",
        uid = user_id(),
        gid = group_id(),
    ));
    // need a simple script to add symlinks, but not override existing files.
    symlink.push(format!(
        "prefix=\"{mount_prefix}\"

symlink_recurse() {{
    for f in \"${{1}}\"/*; do
        dst=${{f#\"$prefix\"}}
        if [ -f \"${{dst}}\" ]; then
            echo \"invalid: got unexpected file at ${{dst}}\" 1>&2
            exit 1
        elif [ -d \"${{dst}}\" ]; then
            symlink_recurse \"${{f}}\"
        else
            ln -s \"${{f}}\" \"${{dst}}\"
        fi
    done
}}

symlink_recurse \"${{prefix}}\"
"
    ));
    for (src, dst) in to_symlink {
        symlink.push(format!("ln -s \"{src}\" \"{dst}\"",));
    }
    subcommand_or_exit(engine, "exec")?
        .arg(&container_id)
        .args(["sh", "-c", &symlink.join("\n")])
        .run_and_get_status(msg_info, false)
        .wrap_err("when creating symlinks to provide consistent host/mount paths")?;

    // 6. execute our cargo command inside the container
    let mut docker = engine.subcommand("exec");
    docker.add_user_id(engine.is_rootless);
    docker.add_envvars(&options, toolchain_dirs, msg_info)?;
    docker.add_cwd(&paths)?;
    docker.arg(&container_id);
    docker.add_build_command(toolchain_dirs, &cmd);

    if options.interactive {
        docker.arg("-i");
    }

    bail_container_exited!();

    let (status, command_stdout) =
        docker.run_and_get_output_streamed(msg_info, Stream::Stdout, |line| {
            !is_cargo_json_message(line)
        })?;
    // Per-artifact copies should land inside the host target directory
    // itself, e.g. <project>/target/<triple>/debug/<bin>.
    let host_target_dir = package_dirs.target().to_owned();
    // `docker cp` of a directory into an existing directory creates
    // <dest>/<source-basename>, so the full-directory fallback must use
    // the project root to reproduce <project>/target.
    let host_root_dir = package_dirs
        .target()
        .parent()
        .expect("target directory should have a parent");

    // 7. copy data from our target dir back to host
    bail_container_exited!();
    let mount_target_dir = format!("{}/{}", package_dirs.mount_root(), target_dir);

    if !skip_artifacts
        && data_volume.container_path_exists(&mount_target_dir, mount_prefix, msg_info)?
    {
        if produces_artifacts && !copy_full_target_dir {
            let artifact_files = parse_artifact_filenames(&command_stdout);

            if !artifact_files.is_empty() {
                copy_artifacts_from_container(
                    engine,
                    &container_id,
                    &artifact_files,
                    &host_target_dir,
                    &mount_target_dir,
                    msg_info,
                )?;
            } else {
                subcommand_or_exit(engine, "cp")?
                    .arg("-a")
                    .arg(format!("{container_id}:{mount_target_dir}"))
                    .arg(host_root_dir)
                    .run_and_get_status(msg_info, false)?;
            }
        } else {
            subcommand_or_exit(engine, "cp")?
                .arg("-a")
                .arg(format!("{container_id}:{mount_target_dir}"))
                .arg(host_root_dir)
                .run_and_get_status(msg_info, false)?;
        }
    }

    ChildContainer::finish_static(is_tty, msg_info);

    Ok(Some(status))
}

#[cfg(test)]
mod tests {
    use super::{is_cargo_json_message, parse_artifact_filenames};
    use crate::docker::EngineType;

    #[test]
    fn cargo_json_message_detection() {
        assert!(is_cargo_json_message(
            r#"{"reason":"compiler-artifact","package_id":"path+file:///project/hello","target":{"kind":["bin"],"name":"hello"},"profile":{"opt_level":"s"},"features":[],"filenames":["/project/target/debug/hello"],"executable":"/project/target/debug/hello"}"#
        ));
        assert!(is_cargo_json_message(
            r#"{"reason":"build-finished","success":true}"#
        ));
        assert!(is_cargo_json_message(
            r#"{"reason":"compiler-message","message":{"level":"warning","message":"unused"}}"#
        ));
        assert!(!is_cargo_json_message("Hello, world!"));
        assert!(!is_cargo_json_message(""));
        assert!(!is_cargo_json_message("not json at all"));
        assert!(!is_cargo_json_message(r#"{"without":"a reason key"}"#));
        assert!(!is_cargo_json_message("   "));
    }

    #[test]
    fn parse_workspace_artifacts() {
        let json = r#"{"reason":"compiler-artifact","package_id":"path+file:///project/hello","target":{"kind":["bin"],"name":"hello"},"profile":{"opt_level":"s"},"features":[],"filenames":["/project/target/debug/hello","/project/target/debug/hello.d"],"executable":"/project/target/debug/hello"}"#;
        let out = parse_artifact_filenames(json);
        assert_eq!(
            out,
            vec![
                "/project/target/debug/hello",
                "/project/target/debug/hello.d",
            ]
        );
    }

    #[test]
    fn parse_skips_deps_artifacts_keeps_executable() {
        let json = concat!(
            r#"{"reason":"compiler-artifact","package_id":"path+file:///project/lib","target":{"kind":["lib"],"name":"lib"},"profile":{"opt_level":"s"},"features":[],"filenames":["/project/target/debug/deps/liblib-abc123.rlib","/project/target/debug/deps/liblib-abc123.rmeta","/project/target/debug/deps/liblib-abc123.d"],"executable":null}"#,
            "\n",
            r#"{"reason":"compiler-artifact","package_id":"path+file:///project/app","target":{"kind":["bin"],"name":"app"},"profile":{"opt_level":"s"},"features":[],"filenames":["/project/target/debug/app","/project/target/debug/deps/app-def456"],"executable":"/project/target/debug/app"}"#,
            "\n",
            r#"{"reason":"compiler-artifact","package_id":"path+file:///project/itest","target":{"kind":["test"],"name":"itest"},"profile":{"test":true,"opt_level":"s"},"features":[],"filenames":["/project/target/debug/deps/itest-789abc"],"executable":"/project/target/debug/deps/itest-789abc"}"#,
        );
        let out = parse_artifact_filenames(json);
        assert_eq!(
            out,
            vec![
                "/project/target/debug/deps/liblib-abc123.d",
                "/project/target/debug/app",
                "/project/target/debug/deps/app-def456",
                "/project/target/debug/deps/itest-789abc"
            ]
        );
    }

    #[test]
    fn parse_skips_program_output_and_non_workspace() {
        let json = concat!(
            "Hello, world!\n",
            r#"{"reason":"compiler-artifact","package_id":"registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0","target":{"kind":["lib"],"name":"serde"},"profile":{"opt_level":"s"},"features":[],"filenames":["/project/target/debug/deps/libserde.rlib"],"executable":null}"#,
            "\n",
            r#"{"reason":"build-finished","success":true}"#,
        );
        assert!(parse_artifact_filenames(json).is_empty());
    }

    #[test]
    fn parse_skips_empty_input() {
        assert!(parse_artifact_filenames("").is_empty());
        assert!(parse_artifact_filenames("\n  \n").is_empty());
    }

    #[test]
    fn test_dockerignore_copy_dir_with_rel() {
        let src_temp = tempfile::tempdir().unwrap();
        let dst_temp = tempfile::tempdir().unwrap();
        let src = src_temp.path();
        let dst = dst_temp.path();

        std::fs::create_dir_all(src.join("src")).unwrap();
        std::fs::create_dir_all(src.join("target/debug")).unwrap();
        std::fs::create_dir_all(src.join("logs")).unwrap();
        std::fs::create_dir_all(src.join("temp")).unwrap();

        std::fs::write(src.join("Cargo.toml"), "cargo").unwrap();
        std::fs::write(src.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(src.join("target/debug/app"), "binary").unwrap();
        std::fs::write(src.join("logs/app.log"), "log").unwrap();
        std::fs::write(src.join("temp/delete.txt"), "delete").unwrap();
        std::fs::write(src.join("temp/keep.txt"), "keep").unwrap();

        let ignore_content = r#"target/
logs
temp/*
!temp/keep.txt
"#;
        let di = super::DockerIgnore::parse(ignore_content).unwrap();

        super::copy_dir_with_rel(src, src, dst, false, 0, |_, _, rel_path, is_dir| {
            di.is_ignored(rel_path, is_dir)
        })
        .unwrap();

        assert!(dst.join("Cargo.toml").exists());
        assert!(dst.join("src/main.rs").exists());
        assert!(dst.join("temp/keep.txt").exists());

        assert!(!dst.join("target").exists());
        assert!(!dst.join("logs").exists());
        assert!(!dst.join("temp/delete.txt").exists());
    }

    #[test]
    fn test_dockerignore_fingerprint() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "// code").unwrap();
        std::fs::write(root.join("target/artifact"), "build").unwrap();
        std::fs::write(root.join("debug.log"), "log").unwrap();
        std::fs::write(
            root.join(".dockerignore"),
            r#"target/
*.log
"#,
        )
        .unwrap();

        let di = super::DockerIgnore::from_dir(root, EngineType::Docker, &mut Default::default())
            .unwrap();
        let fp = super::Fingerprint::read_dir(root, true, &di).unwrap();

        assert!(fp.map.contains_key("src/lib.rs"));
        assert!(fp.map.contains_key(".dockerignore"));
        assert!(!fp.map.contains_key("target/artifact"));
        assert!(!fp.map.contains_key("debug.log"));
    }

    #[test]
    fn test_dockerignore_copy_dir_with_dir_exception() {
        let src_temp = tempfile::tempdir().unwrap();
        let dst_temp = tempfile::tempdir().unwrap();
        let src = src_temp.path();
        let dst = dst_temp.path();

        std::fs::create_dir_all(src.join("target/debug")).unwrap();
        std::fs::write(src.join("target/debug/app"), "binary").unwrap();
        std::fs::write(src.join("target/keep.txt"), "keep").unwrap();
        std::fs::write(src.join("target/delete.txt"), "delete").unwrap();

        let ignore_content = r#"target/
!target/keep.txt
"#;
        let di = super::DockerIgnore::parse(ignore_content).unwrap();

        super::copy_dir_with_rel(src, src, dst, false, 0, |_, _, rel_path, is_dir| {
            if is_dir {
                di.is_dir_ignored(rel_path)
            } else {
                di.is_ignored(rel_path, false)
            }
        })
        .unwrap();

        assert!(dst.join("target/keep.txt").exists());
        assert!(!dst.join("target/delete.txt").exists());
        assert!(!dst.join("target/debug").exists());
    }

    #[test]
    fn test_dockerignore_fingerprint_with_dir_exception() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("target/debug/app"), "binary").unwrap();
        std::fs::write(root.join("target/keep.txt"), "keep").unwrap();
        std::fs::write(
            root.join(".dockerignore"),
            r#"target/
!target/keep.txt
"#,
        )
        .unwrap();

        let di = super::DockerIgnore::from_dir(root, EngineType::Docker, &mut Default::default())
            .unwrap();
        let fp = super::Fingerprint::read_dir(root, true, &di).unwrap();

        assert!(fp.map.contains_key("target/keep.txt"));
        assert!(!fp.map.contains_key("target/debug/app"));
    }
}
