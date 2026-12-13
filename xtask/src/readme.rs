use std::collections::BTreeMap;

use crate::ImageTarget;
use crate::util::{get_cargo_workspace, get_matrix};

const START: &str = "<!-- versions:start -->";
const END: &str = "<!-- versions:end -->";
const GROUPS: [(&str, &str, &str, &str); 8] = [
    ("Linux (glibc)", "glibc", "GCC", "QEMU"),
    ("Linux (musl)", "musl", "GCC", "QEMU"),
    ("Android (bionic)", "API", "Clang", "QEMU"),
    ("Windows", "MinGW-w64", "GCC", "Wine"),
    ("BSD", "libc", "GCC", "Runner"),
    ("Solaris and illumos", "libc", "GCC", "Runner"),
    ("Bare metal", "newlib", "GCC", "QEMU"),
    ("WebAssembly", "emscripten", "Clang", "Runner"),
];
const OTHER_TOOLS: [(&str, &str); 4] = [
    ("gfortran", "GFortran"),
    ("binutils", "binutils"),
    ("cmake", "CMake"),
    ("libclang", "libclang"),
];

fn row_name(row: &str) -> Option<&str> {
    row.strip_prefix("<tr><td><code>")?
        .split_once("</code>")
        .map(|(name, _)| name)
}

fn row_footnote(row: &str) -> &str {
    row.split_once("</code>")
        .and_then(|(_, rest)| rest.split_once("</td>"))
        .map_or("", |(footnote, _)| footnote)
}

fn group(name: &str) -> Option<usize> {
    let group = if name.contains("-android") {
        2
    } else if name.contains("-linux-gnu") {
        0
    } else if name.contains("-linux-musl") {
        1
    } else if name.contains("-windows-") {
        3
    } else if ["freebsd", "netbsd", "dragonfly"]
        .iter()
        .any(|os| name.ends_with(os))
    {
        4
    } else if name.ends_with("-solaris") || name.ends_with("-illumos") {
        5
    } else if name.contains("-none-") {
        6
    } else if name.ends_with("-emscripten") {
        7
    } else {
        return None;
    };
    Some(group)
}

fn os_name(os: &str) -> String {
    match os.split_once(' ') {
        Some(("ubuntu", version)) => format!("Ubuntu {version}"),
        Some(("centos", version)) => format!("CentOS {version}"),
        _ => os.to_owned(),
    }
}

pub fn versions_row(
    target: &ImageTarget,
    versions: &BTreeMap<String, String>,
    footnote: &str,
) -> String {
    let get = |tool: &str| versions.get(tool).map(String::as_str);
    let na = |tool: &str| get(tool).unwrap_or("N/A").to_owned();
    let libc = match (get("libc"), get("android-api")) {
        (Some(release), Some(api)) => format!("{api} (Android {release})"),
        _ => na("libc"),
    };
    let (_, _, group_cc, group_runner) =
        group(&target.alt()).map_or(("", "", "", ""), |group| GROUPS[group]);
    let named = |name: &str, header: &str, version: &str| {
        if name == header {
            version.to_owned()
        } else {
            format!("{name} {version}")
        }
    };
    let cc = match (get("cc-family"), get("cc")) {
        (Some("gcc"), Some(cc)) => named("GCC", group_cc, cc),
        (Some("clang"), Some(cc)) => named("Clang", group_cc, cc),
        _ => na("cc"),
    };
    let runner = match (get("qemu"), get("wine")) {
        (Some(qemu), _) => named("QEMU", group_runner, qemu),
        (None, Some(wine)) => named("Wine", group_runner, wine),
        (None, None) => "N/A".to_owned(),
    };
    let cxx = if get("cxx") == Some("true") {
        "✓"
    } else {
        ""
    };
    let has_test = get_matrix()
        .iter()
        .any(|t| t.to_image_target() == *target && t.has_test(&t.target));
    let test = if has_test { "✓" } else { "" };
    let tools: String = OTHER_TOOLS
        .iter()
        .filter_map(|(tool, name)| Some(format!("<tr><td>{name}</td><td>{}</td></tr>", get(tool)?)))
        .collect();
    let other = match (get("os"), tools.is_empty()) {
        (None, true) => String::new(),
        (os, _) => format!(
            "<details><summary>{}</summary><table>{tools}</table></details>",
            os.map_or_else(|| "Tools".to_owned(), os_name)
        ),
    };
    format!(
        "<tr><td><code>{}</code>{footnote}</td><td>{libc}</td><td>{}</td><td>{cxx}</td>\
         <td>{}</td><td>{test}</td><td>{other}</td></tr>",
        target.alt(),
        cc,
        runner,
    )
}

pub fn current_rows(readme: &str) -> cross::Result<BTreeMap<String, String>> {
    let (_, rest) = readme
        .split_once(START)
        .ok_or_else(|| eyre::eyre!("README.md has no `{START}` marker"))?;
    let (table, _) = rest
        .split_once(END)
        .ok_or_else(|| eyre::eyre!("README.md has no `{END}` marker"))?;
    Ok(table
        .lines()
        .filter_map(|l| Some((row_name(l)?.to_owned(), l.to_owned())))
        .collect())
}

fn strip_tags(html: &str) -> String {
    let mut text = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    text
}

fn row_values(row: &str) -> Vec<(String, String)> {
    let cells: Vec<String> = row
        .split("<td>")
        .skip(2)
        .map(|cell| strip_tags(cell).trim().to_owned())
        .collect();
    let (columns, tools) = cells.split_at(cells.len().min(6));
    ["libc", "Compiler", "C++", "Runner", "test", "OS"]
        .iter()
        .zip(columns)
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .chain(
            tools
                .chunks(2)
                .map(|pair| (pair[0].clone(), pair.get(1).cloned().unwrap_or_default())),
        )
        .collect()
}

pub fn changes(current: &str, expected: &str) -> Vec<String> {
    let current = row_values(current);
    let expected = row_values(expected);
    let value = |values: &[(String, String)], name: &str| {
        values
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(|| "none".to_owned(), |(_, v)| v.clone())
    };
    let mut names: Vec<&str> = current.iter().map(|(n, _)| n.as_str()).collect();
    for (name, _) in &expected {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    names
        .into_iter()
        .filter_map(|name| {
            let (old, new) = (value(&current, name), value(&expected, name));
            (old != new).then(|| format!("{name}: {old} → {new}"))
        })
        .collect()
}

pub fn outdated_row(
    target: &ImageTarget,
    versions: &BTreeMap<String, String>,
) -> cross::Result<Option<(String, Vec<String>)>> {
    let readme = cross::file::read(get_cargo_workspace().join("README.md"))?;
    let rows = current_rows(&readme)?;
    let Some(current) = rows.get(&target.alt()) else {
        let expected = versions_row(target, versions, "");
        return Ok(Some((expected, vec!["no row in README.md".to_owned()])));
    };
    let expected = versions_row(target, versions, row_footnote(current));
    Ok((*current != expected).then(|| {
        let changes = changes(current, &expected);
        (expected, changes)
    }))
}

pub fn update_versions(
    versions: &BTreeMap<ImageTarget, BTreeMap<String, String>>,
) -> cross::Result<()> {
    let path = get_cargo_workspace().join("README.md");
    let readme = cross::file::read(&path)?;
    let mut rows = current_rows(&readme)?;
    for (target, versions) in versions {
        let footnote = rows
            .get(&target.alt())
            .map(|row| row_footnote(row).to_owned())
            .unwrap_or_default();
        rows.insert(target.alt(), versions_row(target, versions, &footnote));
    }

    let (before, rest) = readme
        .split_once(START)
        .expect("current_rows has already checked this");
    let (_, after) = rest
        .split_once(END)
        .expect("current_rows has already checked this");
    let mut grouped: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (name, row) in rows {
        let group =
            group(&name).ok_or_else(|| eyre::eyre!("no group in the README table for `{name}`"))?;
        grouped.entry(group).or_default().push(row);
    }
    let mut table = vec!["<table>".to_owned()];
    for (group, rows) in grouped {
        let (heading, libc, cc, runner) = GROUPS[group];
        table.push(format!(
            "<tr><th colspan=\"7\" align=\"left\">{heading}</th></tr>"
        ));
        table.push(format!(
            "<tr><th>Target</th><th>{libc}</th><th>{cc}</th><th>C++</th><th>{runner}</th>\
             <th><code>test</code></th><th width=\"200\">Other tools</th></tr>"
        ));
        table.extend(rows);
    }
    table.push("</table>".to_owned());
    std::fs::write(
        &path,
        format!("{before}{START}\n{}\n{END}{after}", table.join("\n")),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, sub: Option<&str>) -> ImageTarget {
        ImageTarget {
            name: name.to_owned(),
            sub: sub.map(ToOwned::to_owned),
        }
    }

    fn versions(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn row_round_trip() {
        let row = versions_row(
            &target("aarch64-linux-android", None),
            &versions(&[
                ("libc", "9"),
                ("android-api", "28"),
                ("cc", "14.0.6"),
                ("cc-family", "clang"),
                ("cxx", "true"),
                ("os", "ubuntu 24.04"),
                ("cmake", "3.23.1"),
            ]),
            " [1]",
        );
        assert_eq!(row_name(&row), Some("aarch64-linux-android"));
        assert_eq!(row_footnote(&row), " [1]");
        assert!(row.contains(">28 (Android 9)<"));
        assert!(row.contains("<td>14.0.6</td>"));
        assert!(row.contains("<summary>Ubuntu 24.04</summary>"));
        assert!(row.contains("<tr><td>CMake</td><td>3.23.1</td></tr>"));
        assert!(!row.contains("GFortran"));
    }

    #[test]
    fn every_target_has_a_group() {
        for target in get_matrix().iter().filter(|t| !t.disabled && !t.special) {
            let target = target.to_image_target();
            if target.has_ci_image() {
                assert!(group(&target.alt()).is_some(), "{}", target.alt());
            }
        }
    }

    #[test]
    fn sub_target_name() {
        let row = versions_row(
            &target("x86_64-unknown-linux-gnu", Some("centos")),
            &versions(&[("libc", "2.17")]),
            "",
        );
        assert_eq!(row_name(&row), Some("x86_64-unknown-linux-gnu:centos"));
        assert!(row.contains(">N/A<"));
    }
}
