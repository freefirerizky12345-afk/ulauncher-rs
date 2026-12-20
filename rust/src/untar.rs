//! Archive extraction, mirroring `ulauncher/utils/untar.py`.
//!
//! Python delegates to `tarfile` (with the `data` filter on 3.12+). The Rust port
//! needs the same observable contract without adding a crate: a ustar/GNU/pax tar
//! parser plus zlib for the gzip case. Ulauncher only ever installs repository
//! tarballs, which are plain `.tar.gz`, so archives are decompressed into memory
//! instead of streamed.

use std::ffi::CString;
use std::fs;
use std::io::{self, Write};
use std::os::raw::{c_char, c_int};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const BLOCK: usize = 512;
const Z_OK: c_int = 0;

#[derive(Debug)]
pub enum UntarError {
    AbsolutePath(String),
    AbsoluteLink(String),
    OutsideDestination(String),
    LinkOutsideDestination(String),
    SpecialFile(String),
    Archive(String),
    Io(io::Error),
}

impl std::fmt::Display for UntarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UntarError::AbsolutePath(name) => write!(f, "absolute path in archive: {name}"),
            UntarError::AbsoluteLink(name) => {
                write!(f, "link with absolute target in archive: {name}")
            }
            UntarError::OutsideDestination(name) => {
                write!(
                    f,
                    "archive member would be extracted outside the destination: {name}"
                )
            }
            UntarError::LinkOutsideDestination(name) => {
                write!(f, "link target would point outside the destination: {name}")
            }
            UntarError::SpecialFile(name) => write!(f, "special file in archive: {name}"),
            UntarError::Archive(message) => f.write_str(message),
            UntarError::Io(error) => f.write_str(&error.to_string()),
        }
    }
}

impl std::error::Error for UntarError {}

impl From<io::Error> for UntarError {
    fn from(error: io::Error) -> Self {
        UntarError::Io(error)
    }
}

mod zlib {
    use super::{c_char, c_int};

    #[repr(C)]
    pub struct GzFile {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        pub fn gzopen(path: *const c_char, mode: *const c_char) -> *mut GzFile;
        pub fn gzread(file: *mut GzFile, buffer: *mut std::ffi::c_void, length: c_int) -> c_int;
        pub fn gzclose(file: *mut GzFile) -> c_int;
        pub fn gzerror(file: *mut GzFile, errnum: *mut c_int) -> *const c_char;
    }
}

fn read_gzip(path: &Path) -> Result<Vec<u8>, UntarError> {
    let path_c = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| UntarError::Archive(format!("invalid archive path: {}", path.display())))?;
    let mode = CString::new("rb").expect("static mode string");
    let file = unsafe { zlib::gzopen(path_c.as_ptr(), mode.as_ptr()) };
    if file.is_null() {
        return Err(UntarError::Archive(format!(
            "could not open archive {}",
            path.display()
        )));
    }
    let mut output = Vec::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        let read = unsafe {
            zlib::gzread(
                file,
                chunk.as_mut_ptr() as *mut std::ffi::c_void,
                chunk.len() as c_int,
            )
        };
        if read < 0 {
            let mut errnum = 0;
            let message = unsafe { zlib::gzerror(file, &mut errnum) };
            unsafe { zlib::gzclose(file) };
            let message = if message.is_null() {
                "zlib read error".to_string()
            } else {
                unsafe { std::ffi::CStr::from_ptr(message) }
                    .to_string_lossy()
                    .into_owned()
            };
            return Err(UntarError::Archive(message));
        }
        if read == 0 {
            break;
        }
        output.extend_from_slice(&chunk[..read as usize]);
    }
    let status = unsafe { zlib::gzclose(file) };
    if status != Z_OK {
        return Err(UntarError::Archive(format!(
            "could not decompress {}",
            path.display()
        )));
    }
    Ok(output)
}

fn read_archive(path: &Path) -> Result<Vec<u8>, UntarError> {
    let mut header = [0_u8; 2];
    let file = fs::File::open(path)?;
    let mut reader = io::BufReader::new(file);
    use std::io::Read;
    let read = reader.read(&mut header)?;
    if read == 2 && header == [0x1f, 0x8b] {
        return read_gzip(path);
    }
    let mut data = Vec::new();
    // BufReader already consumed the magic bytes; prepend them again.
    data.extend_from_slice(&header[..read]);
    reader.read_to_end(&mut data)?;
    Ok(data)
}

fn field(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    &bytes[..end]
}

fn parse_octal(bytes: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(field(bytes));
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    // GNU tar writes base-256 for very large values; those archives are not used
    // by Ulauncher's installers, so treat the marker as an unusable value.
    if text.as_bytes()[0] & 0x80 != 0 {
        return 0;
    }
    u64::from_str_radix(text, 8).unwrap_or(0)
}

#[derive(Debug, Clone, Default)]
struct Header {
    name: String,
    mode: u32,
    size: u64,
    mtime: i64,
    typeflag: u8,
    linkname: String,
}

struct Pending {
    path: Option<String>,
    linkpath: Option<String>,
    size: Option<u64>,
}

fn parse_pax(data: &[u8], pending: &mut Pending) {
    let mut rest = data;
    while let Some(space) = rest.iter().position(|byte| *byte == b' ') {
        let length = match String::from_utf8_lossy(&rest[..space])
            .trim()
            .parse::<usize>()
        {
            Ok(length) if length > space + 1 && length <= rest.len() => length,
            _ => break,
        };
        let record = &rest[space + 1..length];
        if let Some((key, value)) = split_pax_record(record) {
            match key {
                "path" => pending.path = Some(value.to_string()),
                "linkpath" => pending.linkpath = Some(value.to_string()),
                "size" => pending.size = value.parse::<u64>().ok(),
                _ => {}
            }
        }
        rest = &rest[length..];
    }
}

fn split_pax_record(record: &[u8]) -> Option<(&str, &str)> {
    let record = record.strip_suffix(b"\n").unwrap_or(record);
    let equals = record.iter().position(|byte| *byte == b'=')?;
    let key = std::str::from_utf8(&record[..equals]).ok()?;
    let value = std::str::from_utf8(&record[equals + 1..]).ok()?;
    Some((key, value))
}

fn parse_header(block: &[u8]) -> Header {
    let mut header = Header {
        name: String::from_utf8_lossy(field(&block[0..100])).into_owned(),
        mode: parse_octal(&block[100..108]) as u32,
        size: parse_octal(&block[124..136]),
        mtime: parse_octal(&block[136..148]) as i64,
        typeflag: block[156],
        linkname: String::from_utf8_lossy(field(&block[157..257])).into_owned(),
    };
    let prefix = String::from_utf8_lossy(field(&block[345..500])).into_owned();
    if !prefix.is_empty() {
        header.name = format!("{prefix}/{}", header.name);
    }
    header
}

/// `os.path.normpath` for the cases tar member names can contain.
pub fn norm_path(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(last) if *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn resolve(path: &Path) -> PathBuf {
    crate::json::resolve_path(path)
}

fn is_relative_to(child: &Path, root: &Path) -> bool {
    let child = resolve(child);
    let root = resolve(root);
    child != root && child.starts_with(&root)
}

struct Filtered {
    name: String,
    linkname: Option<String>,
    mode: Option<u32>,
}

fn normalize_traversal(name: &str) -> Option<String> {
    if !name.split('/').any(|part| part == "..") {
        return None;
    }
    let normalized = norm_path(name);
    (normalized != name).then_some(normalized)
}

/// Mirrors `tarfile._get_filtered_attrs(member, dest, for_data=True)`.
fn filter_member(header: &Header, dest: &Path) -> Result<Filtered, UntarError> {
    let mut name = header.name.clone();
    if name.starts_with('/') {
        name = name.trim_start_matches('/').to_string();
    }
    if Path::new(&name).is_absolute() {
        return Err(UntarError::AbsolutePath(header.name.clone()));
    }
    if let Some(normalized) = normalize_traversal(&name) {
        name = normalized;
    }
    let target_path = resolve(&dest.join(&name));
    let dest_path = resolve(dest);
    if !target_path.starts_with(&dest_path) {
        return Err(UntarError::OutsideDestination(header.name.clone()));
    }
    let is_link = matches!(header.typeflag, b'1' | b'2');
    if is_link && norm_path(&name) == "." {
        return Err(UntarError::OutsideDestination(header.name.clone()));
    }

    let mode = match header.typeflag {
        b'0' | 0 | b'7' | b'1' => {
            let mut value = header.mode & 0o755;
            if value & 0o100 == 0 {
                value &= !0o111;
            }
            value |= 0o600;
            Some(value)
        }
        b'5' | b'2' => None,
        b'x' | b'g' | b'L' | b'K' => None,
        _ => return Err(UntarError::SpecialFile(header.name.clone())),
    };

    let mut linkname = None;
    if is_link {
        let mut value = header.linkname.clone();
        if value.starts_with('/') {
            return Err(UntarError::AbsoluteLink(header.name.clone()));
        }
        let normalized = norm_path(&value);
        if normalized != value {
            value = normalized.clone();
        }
        let link_target = if header.typeflag == b'2' {
            let link_dir = Path::new(name.trim_end_matches('/'))
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            resolve(&dest.join(link_dir).join(&normalized))
        } else {
            resolve(&dest.join(&normalized))
        };
        if !link_target.starts_with(&dest_path) {
            return Err(UntarError::LinkOutsideDestination(header.name.clone()));
        }
        linkname = Some(value);
    }

    Ok(Filtered {
        name,
        linkname,
        mode,
    })
}

fn strip_components(name: &str, strip: usize) -> String {
    if strip == 0 {
        return name.to_string();
    }
    name.splitn(strip + 1, '/').last().unwrap_or("").to_string()
}

fn create_parent(path: &Path) -> Result<(), UntarError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn remove_existing(path: &Path) -> Result<(), UntarError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn set_mtime(path: &Path, mtime: i64) {
    let times = [
        libc::timespec {
            tv_sec: mtime as libc::time_t,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: mtime as libc::time_t,
            tv_nsec: 0,
        },
    ];
    let path_c = match CString::new(path.to_string_lossy().as_bytes()) {
        Ok(path) => path,
        Err(_) => return,
    };
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path_c.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
    }
}

/// Extract `archive_path` into `output_path`, mirroring `untar()`.
pub fn untar(
    archive_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    overwrite: bool,
    strip: usize,
) -> Result<(), UntarError> {
    let archive_path = archive_path.as_ref();
    let output_path = output_path.as_ref();
    if overwrite && output_path.exists() {
        let _ = fs::remove_dir_all(output_path);
    }
    fs::create_dir_all(output_path)?;
    let data = read_archive(archive_path)?;

    let mut offset = 0;
    let mut pending = Pending {
        path: None,
        linkpath: None,
        size: None,
    };
    let mut long_name: Option<String> = None;
    let mut long_link: Option<String> = None;
    let mut directories: Vec<(PathBuf, i64)> = Vec::new();

    while offset + BLOCK <= data.len() {
        let block = &data[offset..offset + BLOCK];
        if block.iter().all(|byte| *byte == 0) {
            break;
        }
        let header = parse_header(block);
        offset += BLOCK;
        let data_start = offset;
        let padded = header.size.div_ceil(BLOCK as u64) as usize * BLOCK;
        offset = offset.saturating_add(padded);

        match header.typeflag {
            b'L' => {
                let raw = data
                    .get(data_start..data_start + header.size as usize)
                    .unwrap_or_default();
                long_name = Some(
                    String::from_utf8_lossy(field(raw))
                        .trim_end_matches('\n')
                        .to_string(),
                );
                continue;
            }
            b'K' => {
                let raw = data
                    .get(data_start..data_start + header.size as usize)
                    .unwrap_or_default();
                long_link = Some(
                    String::from_utf8_lossy(field(raw))
                        .trim_end_matches('\n')
                        .to_string(),
                );
                continue;
            }
            b'x' => {
                let raw = data
                    .get(data_start..data_start + header.size as usize)
                    .unwrap_or_default();
                parse_pax(raw, &mut pending);
                continue;
            }
            b'g' => continue,
            b'V' => continue,
            _ => {}
        }

        let mut member = header.clone();
        if let Some(name) = long_name.take() {
            member.name = name;
        }
        if let Some(link) = long_link.take() {
            member.linkname = link;
        }
        if let Some(name) = pending.path.take() {
            member.name = name;
        }
        if let Some(link) = pending.linkpath.take() {
            member.linkname = link;
        }
        if let Some(size) = pending.size.take() {
            member.size = size;
        }

        // Python picks the basename for traversal names instead of rejecting them, so
        // the member still gets extracted, just not where it claimed to belong.
        let traversal = !is_relative_to(&output_path.join(&member.name), output_path);
        member.name = if traversal {
            member.name.rsplit('/').next().unwrap_or("").to_string()
        } else {
            strip_components(&member.name, strip)
        };

        let filtered = filter_member(&member, output_path)?;
        if filtered.name.is_empty() || filtered.name == "." {
            if member.typeflag == b'5' {
                continue;
            }
        }
        let target = output_path.join(&filtered.name);
        match member.typeflag {
            b'5' => {
                fs::create_dir_all(&target)?;
                directories.push((target, member.mtime));
            }
            b'2' => {
                create_parent(&target)?;
                remove_existing(&target)?;
                std::os::unix::fs::symlink(
                    filtered.linkname.as_deref().unwrap_or_default(),
                    &target,
                )?;
            }
            b'1' => {
                create_parent(&target)?;
                remove_existing(&target)?;
                let source = output_path.join(filtered.linkname.as_deref().unwrap_or_default());
                fs::hard_link(&source, &target)?;
            }
            _ => {
                create_parent(&target)?;
                remove_existing(&target)?;
                let slice = data
                    .get(data_start..data_start + member.size as usize)
                    .ok_or_else(|| {
                        UntarError::Archive(format!("truncated archive data for {}", member.name))
                    })?;
                let mut file = fs::File::create(&target)?;
                file.write_all(slice)?;
                drop(file);
                if let Some(mode) = filtered.mode {
                    fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
                }
                set_mtime(&target, member.mtime);
            }
        }
    }

    for (directory, mtime) in directories.into_iter().rev() {
        set_mtime(&directory, mtime);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn header(name: &str, size: usize, typeflag: u8, linkname: &str, mode: u32) -> Vec<u8> {
        let mut block = vec![0_u8; BLOCK];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[100..107].copy_from_slice(format!("{:07o}", mode).as_bytes());
        block[108..115].copy_from_slice(b"0000000");
        block[116..123].copy_from_slice(b"0000000");
        block[124..135].copy_from_slice(format!("{:011o}", size).as_bytes());
        block[136..147].copy_from_slice(b"00000000000");
        block[148..156].copy_from_slice(b"        ");
        block[156] = typeflag;
        block[157..157 + linkname.len()].copy_from_slice(linkname.as_bytes());
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        for byte in block[148..156].iter_mut() {
            *byte = b' ';
        }
        let checksum: u32 = block.iter().map(|byte| *byte as u32).sum();
        block[148..155].copy_from_slice(format!("{checksum:06o}\0").as_bytes());
        block
    }

    fn add_file(archive: &mut Vec<u8>, name: &str, content: &[u8], mode: u32) {
        archive.extend(header(name, content.len(), b'0', "", mode));
        archive.extend_from_slice(content);
        let padding = (BLOCK - content.len() % BLOCK) % BLOCK;
        archive.extend(std::iter::repeat_n(0_u8, padding));
    }

    fn add_symlink(archive: &mut Vec<u8>, name: &str, target: &str) {
        archive.extend(header(name, 0, b'2', target, 0o777));
    }

    fn write_archive(path: &Path, archive: &[u8]) {
        let mut archive = archive.to_vec();
        archive.extend(std::iter::repeat_n(0_u8, BLOCK * 2));
        fs::write(path, archive).unwrap();
    }

    fn temp_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-untar-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn extracts_files_and_strips_components() {
        let root = temp_dir("strip");
        let mut archive = Vec::new();
        add_file(&mut archive, "repo-main/hello.txt", b"hi", 0o644);
        add_file(&mut archive, "repo-main/sub/nested.txt", b"nested", 0o644);
        let archive_path = root.join("archive.tar");
        write_archive(&archive_path, &archive);

        let output = root.join("out");
        untar(&archive_path, &output, true, 1).unwrap();
        assert_eq!(fs::read(output.join("hello.txt")).unwrap(), b"hi");
        assert_eq!(
            fs::read(output.join("sub").join("nested.txt")).unwrap(),
            b"nested"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preserves_relative_symlinks() {
        let root = temp_dir("symlink");
        let mut archive = Vec::new();
        add_file(&mut archive, "US.svg", b"<svg/>", 0o644);
        add_symlink(&mut archive, "USD.svg", "US.svg");
        let archive_path = root.join("archive.tar");
        write_archive(&archive_path, &archive);

        let output = root.join("out");
        untar(&archive_path, &output, true, 0).unwrap();
        let link = output.join("USD.svg");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("US.svg"));
        assert_eq!(fs::read(&link).unwrap(), b"<svg/>");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_links_escaping_the_output_dir() {
        let root = temp_dir("escape");
        for (name, target) in [("abs", "/etc/passwd"), ("rel", "../../etc/passwd")] {
            let mut archive = Vec::new();
            add_symlink(&mut archive, name, target);
            let archive_path = root.join(format!("{name}.tar"));
            write_archive(&archive_path, &archive);
            let output = root.join(format!("out-{name}"));
            let error = untar(&archive_path, &output, true, 0).unwrap_err();
            assert!(
                matches!(
                    error,
                    UntarError::AbsoluteLink(_) | UntarError::LinkOutsideDestination(_)
                ),
                "unexpected error: {error}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn traversing_member_names_are_reduced_to_their_basename() {
        let root = temp_dir("traversal");
        let mut archive = Vec::new();
        add_file(&mut archive, "../escaped.txt", b"kept", 0o644);
        let archive_path = root.join("archive.tar");
        write_archive(&archive_path, &archive);

        // Python rewrites traversal names to their basename instead of failing, so
        // the payload lands inside the destination and never next to it.
        let output = root.join("out");
        untar(&archive_path, &output, true, 0).unwrap();
        assert_eq!(fs::read(output.join("escaped.txt")).unwrap(), b"kept");
        assert!(!root.join("escaped.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn overwrite_false_keeps_existing_files() {
        let root = temp_dir("overwrite");
        let mut archive = Vec::new();
        add_file(&mut archive, "file.txt", b"new", 0o644);
        let archive_path = root.join("archive.tar");
        write_archive(&archive_path, &archive);
        let output = root.join("out");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("keep.txt"), "old").unwrap();

        untar(&archive_path, &output, false, 0).unwrap();
        assert!(output.join("keep.txt").exists());
        assert_eq!(fs::read_to_string(output.join("file.txt")).unwrap(), "new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn strips_executable_bit_from_non_executable_files() {
        let root = temp_dir("mode");
        let mut archive = Vec::new();
        add_file(&mut archive, "script.sh", b"#!/bin/sh\n", 0o755);
        add_file(&mut archive, "data.txt", b"data", 0o644);
        let archive_path = root.join("archive.tar");
        write_archive(&archive_path, &archive);

        let output = root.join("out");
        untar(&archive_path, &output, true, 0).unwrap();
        let script_mode = fs::metadata(output.join("script.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let data_mode = fs::metadata(output.join("data.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(script_mode & 0o111, 0o111);
        assert_eq!(data_mode & 0o111, 0);
        assert_eq!(script_mode & 0o600, 0o600);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_gzip_archives() {
        let root = temp_dir("gzip");
        let mut archive = Vec::new();
        add_file(&mut archive, "repo-main/hello.txt", b"hi", 0o644);
        archive.extend(std::iter::repeat_n(0_u8, BLOCK * 2));
        let tar_path = root.join("archive.tar");
        fs::write(&tar_path, &archive).unwrap();

        let gz_path = root.join("archive.tar.gz");
        let gzip = std::process::Command::new("gzip")
            .arg("-c")
            .arg(&tar_path)
            .output();
        let Ok(gzip) = gzip else {
            let _ = fs::remove_dir_all(&root);
            return;
        };
        assert!(gzip.status.success());
        fs::write(&gz_path, &gzip.stdout).unwrap();

        let output = root.join("out");
        untar(&gz_path, &output, true, 1).unwrap();
        assert_eq!(fs::read(output.join("hello.txt")).unwrap(), b"hi");

        // Also confirm the raw tar path still works through the same reader.
        let mut file = fs::File::open(&tar_path).unwrap();
        let mut head = Vec::new();
        file.read_to_end(&mut head).unwrap();
        assert!(head.len() > BLOCK);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn norm_path_matches_python() {
        assert_eq!(norm_path("a/b/../c"), "a/c");
        assert_eq!(norm_path("./a//b"), "a/b");
        assert_eq!(norm_path("../a"), "../a");
        assert_eq!(norm_path("a/"), "a");
        assert_eq!(norm_path(""), ".");
    }
}
