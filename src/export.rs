use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tempfile::NamedTempFile;

pub(crate) use crate::schema::ExportOutput;

const MAX_SAVE_SUFFIX: usize = 100;

/// Static name rules every save target must pass — the user's `filename` and
/// every derived file name of a set: ASCII letters / digits / `.` / `_` / `-`
/// only, no empty name, no tail dot, no `.` / `-` prefix, no Windows device
/// names and at most 200 bytes. `completion` is the extension the caller
/// completes the name with (`.png`, `.bfp`, …) when it carries none.
pub(crate) fn sanitize_filename(raw: &str, completion: &str) -> Result<String, String> {
    let name = raw;
    if name.is_empty() || name.ends_with('.') {
        return Err("文件名无效".into());
    }
    if name.len() > 200 {
        return Err("文件名不能超过 200 字节".into());
    }
    if name.starts_with('.') {
        return Err("文件名不能以点开头".into());
    }
    if name.starts_with('-') {
        return Err("文件名不能以连字符开头".into());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err("文件名只能包含字母、数字、点、下划线和连字符".into());
    }
    // The stem is the part before the first dot — the same split the device
    // name check below uses. An empty stem (`.png`, `..png`, `.a.png`) always
    // means the name starts with a `.`, which is rejected above, so there is no
    // separate empty-stem branch to reach.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return Err("文件名不能使用 Windows 设备名".into());
    }
    let name = if has_extension(name, completion) {
        name.to_string()
    } else {
        format!("{name}{completion}")
    };
    if name.len() > 200 {
        return Err(format!("文件名补全 {completion} 后不能超过 200 字节"));
    }
    Ok(name)
}

/// The trailing extension tokens `save_image` recognizes as file-name
/// extensions (case-insensitive, longest match wins over shorter ones such as
/// `.bfp` inside `.bflog.jsonl.zst`). Anything else — `cat.jpg`, `cat.json` —
/// stays part of the stem and is completed like a bare name, exactly as the
/// pixel-art modes have always done.
const KNOWN_EXTENSIONS: [&str; 4] = [".bflog.jsonl.zst", ".manifest.json", ".bfp", ".png"];

/// `true` when `name` ends with `extension`, ignoring ASCII case.
fn has_extension(name: &str, extension: &str) -> bool {
    name.len() >= extension.len()
        && name
            .get(name.len() - extension.len()..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(extension))
}

/// Split `cat.PNG` into `("cat", ".PNG")`; a name without a recognized
/// extension splits into `(name, "")`. The longest recognized extension wins,
/// so `cat.bflog.jsonl.zst` splits at `.bflog.jsonl.zst`, not at `.zst`.
fn split_extension(name: &str) -> (&str, &str) {
    for extension in KNOWN_EXTENSIONS {
        if name.len() > extension.len() && has_extension(name, extension) {
            return name.split_at(name.len() - extension.len());
        }
    }
    (name, "")
}

pub(crate) fn timestamp_stem() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("pixeldraw-{secs}")
}

/// Which file of a `save_image` export set a role writes: the three-file data
/// trio of `output=bfp` or the two PNG images of the pixel-art
/// modes. Role order is also file order — the trio first, then the images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportRole {
    Bfp,
    Log,
    Manifest,
    Pixel,
    Pattern,
}

impl ExportRole {
    /// The canonical extension this role's file carries.
    pub(crate) fn extension(self) -> &'static str {
        match self {
            ExportRole::Bfp => ".bfp",
            ExportRole::Log => ".bflog.jsonl.zst",
            ExportRole::Manifest => ".manifest.json",
            ExportRole::Pixel | ExportRole::Pattern => ".png",
        }
    }
}

/// The role set one `save_image` `output` writes, in encode/file order: the
/// three-file data trio first, then the images.
impl ExportOutput {
    pub(crate) fn roles(self) -> &'static [ExportRole] {
        match self {
            ExportOutput::Bfp => &[ExportRole::Bfp, ExportRole::Log, ExportRole::Manifest],
            ExportOutput::Pixel => &[ExportRole::Pixel],
            ExportOutput::Pattern => &[ExportRole::Pattern],
            ExportOutput::Both => &[ExportRole::Pixel, ExportRole::Pattern],
            ExportOutput::All => &[
                ExportRole::Bfp,
                ExportRole::Log,
                ExportRole::Manifest,
                ExportRole::Pixel,
                ExportRole::Pattern,
            ],
        }
    }
}

/// The complete name of one export in the set derived from `base` on
/// auto-naming retry `retry` (0 = first attempt). Every role writes
/// `{stem}[-<k>]{role suffix}{extension}`: the data trio keeps bare stem names
/// (`cat.bfp` + `cat.bflog.jsonl.zst` + `cat.manifest.json`), the pixel file
/// keeps the base name and the `both` / `all` companion is
/// `{stem}-pattern.png`, never a bare `{stem}.png`. A retry `k >= 1` inserts
/// `-<k>` after the stem and before every derived suffix:
/// `B-<k>.bfp` / `B-<k>.bflog.jsonl.zst` / `B-<k>.manifest.json` / `B-<k>.png` /
/// `B-<k>-pattern.png`, never `B-pattern-<k>.png`. The user's extension
/// spelling survives on the one role that matches it (`cat.PNG` stays
/// `cat.PNG`), and an extension the chosen `output` never writes is a clear
/// rejection. Every generated name is re-validated, so a suffix that pushes a
/// name past the 200-byte cap errors out instead of being truncated or failing
/// at write time.
fn export_names(base: &str, output: ExportOutput, retry: usize) -> Result<Vec<String>, String> {
    sanitize_filename(base, "")?;
    let roles = output.roles();
    let (stem, ext) = split_extension(base);
    let primary = roles
        .iter()
        .position(|role| !ext.is_empty() && has_extension(ext, role.extension()));
    if !ext.is_empty() && primary.is_none() {
        // Several roles may share one extension (`both` writes two `.png`
        // files); the allowed list names each extension once.
        let mut allowed: Vec<&str> = Vec::new();
        for role in roles {
            let extension = role.extension();
            if !allowed.contains(&extension) {
                allowed.push(extension);
            }
        }
        return Err(format!(
            "文件名扩展名「{ext}」与 output={} 不匹配：请省略扩展名或使用 {}。",
            output.as_str(),
            allowed.join("、")
        ));
    }
    let paired = roles.contains(&ExportRole::Pixel) && roles.contains(&ExportRole::Pattern);
    roles
        .iter()
        .enumerate()
        .map(|(index, role)| {
            let spelled = if primary == Some(index) {
                ext
            } else {
                role.extension()
            };
            let raw = match (retry, *role) {
                (0, ExportRole::Pattern) if paired => {
                    format!("{stem}-pattern{}", ExportRole::Pattern.extension())
                }
                (k, ExportRole::Pattern) if paired => {
                    format!("{stem}-{k}-pattern{}", ExportRole::Pattern.extension())
                }
                (0, _) => format!("{stem}{spelled}"),
                (k, _) => format!("{stem}-{k}{spelled}"),
            };
            sanitize_filename(&raw, role.extension())
        })
        .collect()
}

const EXISTS_MESSAGE: &str = "保存失败：至少一个输出文件已存在；未写入任何文件";

/// A resolved `save_image` export set: the sanitized base name, the roles in
/// encode order, and the retry index planning settled on (0 for the first
/// attempt). Writing starts at `start` and advances by regenerating the whole
/// name set from the **unsuffixed** base, so a concurrent writer can never
/// produce a doubled suffix such as `pixeldraw-<ts>-1-1.png`. Name generation
/// has exactly one owner ([`export_names`]) and it is always driven by the base.
#[derive(Debug)]
pub(crate) struct ExportPlan {
    base: String,
    output: ExportOutput,
    autogenerated: bool,
    start: usize,
}

impl ExportPlan {
    /// Which halves of the set to encode, in the order their names were planned.
    pub(crate) fn roles(&self) -> &'static [ExportRole] {
        self.output.roles()
    }
}

/// `true` when any name of the set already exists in `output_dir`.
fn names_taken(output_dir: &Path, names: &[String]) -> Result<bool, String> {
    for name in names {
        if output_dir
            .join(name)
            .try_exists()
            .map_err(|err| err.to_string())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Resolve the final export file names before any PNG is encoded: derive the
/// pairing from `base`, validate every generated name (legality and the 200-byte
/// cap, including the `both` companion), and walk auto-naming retries (bounded
/// by [`MAX_SAVE_SUFFIX`]) past existing files. An explicit base never retries
/// and fails fast with the all-or-nothing message when any target of the set
/// already exists. The atomic `persist_noclobber` write still guards against
/// races — this preflight is only the fast failure.
///
/// The walk probes the directory up to [`MAX_SAVE_SUFFIX`] + 1 times, so
/// `save_image` runs it inside `spawn_blocking` rather than on an async worker.
pub(crate) fn plan_exports(
    output_dir: &Path,
    base: &str,
    output: ExportOutput,
    autogenerated: bool,
) -> Result<ExportPlan, String> {
    let attempts = if autogenerated { MAX_SAVE_SUFFIX } else { 0 };
    for start in 0..=attempts {
        if !names_taken(output_dir, &export_names(base, output, start)?)? {
            return Ok(ExportPlan {
                base: base.to_string(),
                output,
                autogenerated,
                start,
            });
        }
    }
    Err(EXISTS_MESSAGE.into())
}

/// Why one planned write attempt did not land.
#[derive(Debug)]
enum PersistFailure {
    /// A concurrent writer holds a target name; nothing of this attempt was
    /// written, so an auto-naming plan is free to advance to the next suffix.
    Taken,
    /// A real write failure. The message already names any files that landed.
    Failed(String),
}

/// Build the payload bytes of one write attempt from that attempt's final
/// file names. Most payloads are fixed bytes, but the `manifest` of the data
/// trio names the `.bfp` and log files of its own set — so a set's bytes are
/// assembled per attempt and the manifest can never name a suffix the set did
/// not land on.
pub(crate) type ExportBuilder = dyn Fn(&[String]) -> Result<Vec<Vec<u8>>, String> + Send;

/// Write a planned export set. Names are generated per attempt from the plan's
/// unsuffixed base, so an auto-naming retry yields `<base>-<k>.png` (plus
/// `<base>-<k>-pattern.png` for `both`) instead of appending a second suffix to
/// a name that already carries one. Every attempt revalidates each generated
/// name — a suffix alone can cross the 200-byte cap — preflights the whole set
/// and rebuilds its payloads through `build` before writing it. Each file is
/// atomic, but a set is not a filesystem transaction: a set that loses a target
/// to a concurrent writer mid-way reports the files that did land.
pub(crate) fn persist_exports(
    output_dir: &Path,
    plan: &ExportPlan,
    build: &ExportBuilder,
) -> Result<Vec<PathBuf>, String> {
    let attempts = if plan.autogenerated {
        MAX_SAVE_SUFFIX
    } else {
        plan.start
    };
    for retry in plan.start..=attempts {
        let names = export_names(&plan.base, plan.output, retry)?;
        match persist_named_set(output_dir, &names, build) {
            Ok(paths) => return Ok(paths),
            Err(PersistFailure::Taken) if plan.autogenerated && retry < attempts => {}
            Err(PersistFailure::Taken) => return Err(EXISTS_MESSAGE.into()),
            Err(PersistFailure::Failed(message)) => return Err(message),
        }
    }
    Err(EXISTS_MESSAGE.into())
}

/// Write one set of already-generated names: preflight the complete set,
/// assemble its payloads and persist each file atomically without clobbering.
fn persist_named_set(
    output_dir: &Path,
    names: &[String],
    build: &ExportBuilder,
) -> Result<Vec<PathBuf>, PersistFailure> {
    if names_taken(output_dir, names).map_err(PersistFailure::Failed)? {
        return Err(PersistFailure::Taken);
    }
    let exports = build(names).map_err(PersistFailure::Failed)?;
    debug_assert_eq!(names.len(), exports.len());
    let mut paths = Vec::new();
    for (name, bytes) in names.iter().zip(&exports) {
        match persist_file(output_dir, name, bytes) {
            Ok(path) => paths.push(path),
            Err(WriteError::Taken) if paths.is_empty() => return Err(PersistFailure::Taken),
            Err(WriteError::Taken) => {
                return Err(PersistFailure::Failed(format!(
                    "保存失败：至少一个输出文件已存在；本次已保存：{paths:?}"
                )));
            }
            Err(WriteError::Other(message)) => {
                return Err(PersistFailure::Failed(format!(
                    "{message}；本次已保存：{paths:?}"
                )));
            }
        }
    }
    Ok(paths)
}

/// Why one file did not land.
enum WriteError {
    /// The atomic no-clobber guard found the target name already taken.
    Taken,
    Other(String),
}

/// Land one export file atomically: same-directory temp file, then an atomic
/// rename that never clobbers an existing target.
fn persist_file(output_dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, WriteError> {
    fs::create_dir_all(output_dir).map_err(|err| {
        WriteError::Other(format!("无法创建目录 {}: {err}", output_dir.display()))
    })?;
    let mut temp = NamedTempFile::new_in(output_dir).map_err(|err| {
        WriteError::Other(format!("无法创建临时文件 {}: {err}", output_dir.display()))
    })?;
    temp.write_all(bytes)
        .map_err(|err| WriteError::Other(format!("写入导出文件失败: {err}")))?;
    let path = output_dir.join(name);
    match temp.persist_noclobber(&path) {
        Ok(_) => Ok(path),
        Err(err) if err.error.kind() == ErrorKind::AlreadyExists => Err(WriteError::Taken),
        Err(err) => Err(WriteError::Other(format!(
            "保存失败 {}: {}",
            path.display(),
            err.error
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_set_retries_names_and_reports_late_failures() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a-pattern.png"), b"keep").unwrap();
        // The auto-naming retry suffix is inserted before `-pattern`, so the
        // pair stays matched: `a-1.png` + `a-1-pattern.png`, never
        // `a-pattern-1.png`. The names are resolved before any PNG is encoded.
        let plan = plan_exports(dir.path(), "a.png", ExportOutput::Both, true).unwrap();
        let paths = persist_exports(dir.path(), &plan, &|_| Ok(vec![vec![1], vec![2]])).unwrap();
        assert_eq!(
            paths,
            vec![
                dir.path().join("a-1.png"),
                dir.path().join("a-1-pattern.png")
            ]
        );
        assert_eq!(fs::read(dir.path().join("a-pattern.png")).unwrap(), b"keep");
        assert!(!dir.path().join("a.png").exists());
        // A nested invalid target simulates an I/O failure after the first persist.
        let names = ["first.png".to_string(), "missing/second.png".to_string()];
        let failure =
            persist_named_set(dir.path(), &names, &|_| Ok(vec![vec![1], vec![2]])).unwrap_err();
        let PersistFailure::Failed(message) = failure else {
            panic!("expected a late write failure, got {failure:?}");
        };
        assert!(message.contains("first.png"));
        assert_eq!(fs::read(dir.path().join("first.png")).unwrap(), vec![1]);
    }

    #[test]
    fn validates_filename_without_stripping_paths() {
        assert_eq!(sanitize_filename("cat.png", ".png").unwrap(), "cat.png");
        assert_eq!(sanitize_filename("cat", ".png").unwrap(), "cat.png");
        assert_eq!(sanitize_filename("cat.PNG", ".png").unwrap(), "cat.PNG");
        for name in [
            "",
            " ",
            ".",
            "..",
            "cat.",
            "a b.png",
            " cat.png",
            "cat.png ",
            "../evil.png",
            r"..\evil.png",
            "/cat.png",
            r"C:\cat.png",
            "猫.png",
            "con",
            "PrN.png",
            "aux.tar.png",
            "NUL",
            "COM1.png",
            "lpt9.PNG",
            ".png",
            "..png",
            ".a.png",
            ".hidden.png",
            "-a.png",
            "-foo.png",
        ] {
            assert!(sanitize_filename(name, ".png").is_err(), "{name:?}");
        }
        for prefix in ["COM", "LPT"] {
            for digit in 1..=9 {
                assert!(sanitize_filename(&format!("{prefix}{digit}.png"), ".png").is_err());
            }
        }
        assert!(sanitize_filename("COM0.png", ".png").is_ok());
        assert!(sanitize_filename("LPT10.png", ".png").is_ok());
        assert!(sanitize_filename(&"a".repeat(196), ".png").is_ok());
        assert!(sanitize_filename(&"a".repeat(197), ".png").is_err());
        assert!(sanitize_filename(&format!("{}.png", "a".repeat(197)), ".png").is_err());
    }

    #[test]
    fn auto_collision_retries_and_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let stem = timestamp_stem();
        fs::write(dir.path().join(format!("{stem}.png")), b"original").unwrap();
        // The retry is resolved before encoding: `B-<k>.png`.
        let plan = plan_exports(dir.path(), &stem, ExportOutput::Pixel, true).unwrap();
        let paths =
            persist_exports(dir.path(), &plan, &|_| Ok(vec![b"snapshot".to_vec()])).unwrap();
        assert_eq!(paths, vec![dir.path().join(format!("{stem}-1.png"))]);
        assert_eq!(fs::read(&paths[0]).unwrap(), b"snapshot");
        assert_eq!(
            fs::read(dir.path().join(format!("{stem}.png"))).unwrap(),
            b"original"
        );
        for suffix in 2..=MAX_SAVE_SUFFIX {
            fs::write(dir.path().join(format!("{stem}-{suffix}.png")), b"original").unwrap();
        }
        assert!(plan_exports(dir.path(), &stem, ExportOutput::Pixel, true).is_err());
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            MAX_SAVE_SUFFIX + 1
        );
        assert_eq!(fs::read(&paths[0]).unwrap(), b"snapshot");
    }

    #[test]
    fn rejects_empty_stems_and_dot_or_dash_prefixes() {
        for name in [
            ".png",
            "..png",
            ".a.png",
            "-a.png",
            ".hidden.png",
            "-foo.png",
        ] {
            assert!(sanitize_filename(name, ".png").is_err(), "{name:?}");
        }
        for name in ["cat", "cat.png", "cat.PNG", "COM0.png", "LPT10.png"] {
            assert!(sanitize_filename(name, ".png").is_ok(), "{name:?}");
        }
        // `.`, `_` and `-` in the middle stay allowed.
        assert_eq!(
            sanitize_filename("my-cat_v2.PNG", ".png").unwrap(),
            "my-cat_v2.PNG"
        );
    }

    #[test]
    fn paired_retry_names_insert_the_suffix_before_pattern() {
        let names = export_names("cat", ExportOutput::Both, 0).unwrap();
        assert_eq!(names, vec!["cat.png", "cat-pattern.png"]);
        let names = export_names("cat", ExportOutput::Both, 1).unwrap();
        assert_eq!(names, vec!["cat-1.png", "cat-1-pattern.png"]);
    }

    #[test]
    fn appended_retry_suffix_rechecks_the_name_cap() {
        // 187 + len("-pattern.png") = 199 bytes fits, but the `-1` retry suffix
        // of the companion reaches 201 bytes and must error out, not be written.
        let base = format!("{}.png", "a".repeat(187));
        let names = export_names(&base, ExportOutput::Both, 0).unwrap();
        assert_eq!(names[1].len(), 199);
        let err = export_names(&base, ExportOutput::Both, 1).unwrap_err();
        assert!(err.contains("200"), "{err}");
    }

    /// #202: a concurrent writer that takes the planned name between planning
    /// and writing must push the set to the next suffix, not stack a second
    /// suffix onto the name planning already resolved (`cat-1-1.png`).
    #[test]
    fn a_concurrent_take_advances_the_suffix_without_doubling_it() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_exports(dir.path(), "cat.png", ExportOutput::Pixel, true).unwrap();
        // A concurrent writer lands `cat.png` after planning, before writing.
        fs::write(dir.path().join("cat.png"), b"raced").unwrap();
        let paths = persist_exports(dir.path(), &plan, &|_| Ok(vec![b"mine".to_vec()])).unwrap();
        assert_eq!(paths, vec![dir.path().join("cat-1.png")]);
        assert_eq!(fs::read(dir.path().join("cat-1.png")).unwrap(), b"mine");
        assert_eq!(fs::read(dir.path().join("cat.png")).unwrap(), b"raced");
        assert!(!dir.path().join("cat-1-1.png").exists());
    }

    /// #202: the same advance for a `both` pair, which must move as one unit —
    /// `cat-1.png` + `cat-1-pattern.png`, never a mismatched half.
    #[test]
    fn a_concurrent_take_advances_a_both_pair_together() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_exports(dir.path(), "cat.png", ExportOutput::Both, true).unwrap();
        fs::write(dir.path().join("cat.png"), b"raced").unwrap();
        fs::write(dir.path().join("cat-pattern.png"), b"raced").unwrap();
        let paths = persist_exports(dir.path(), &plan, &|_| Ok(vec![vec![1], vec![2]])).unwrap();
        assert_eq!(
            paths,
            vec![
                dir.path().join("cat-1.png"),
                dir.path().join("cat-1-pattern.png")
            ]
        );
        assert!(!dir.path().join("cat-pattern-1.png").exists());
        assert!(!dir.path().join("cat-1-1.png").exists());
        assert_eq!(fs::read(dir.path().join("cat.png")).unwrap(), b"raced");
        assert_eq!(
            fs::read(dir.path().join("cat-pattern.png")).unwrap(),
            b"raced"
        );
    }

    /// The mismatched-extension error names each allowed extension once, even
    /// when two roles share one (`both` / `all` write two `.png` files).
    #[test]
    fn extension_error_dedupes_shared_extensions() {
        let err = export_names("cat.bfp", ExportOutput::Both, 0).unwrap_err();
        assert_eq!(err.matches(".png").count(), 1, "{err}");
        assert!(err.contains("output=both"), "{err}");
        let err = export_names("cat.png", ExportOutput::Bfp, 0).unwrap_err();
        assert!(
            err.contains(".bfp") && err.contains(".bflog.jsonl.zst"),
            "{err}"
        );
    }
}
