use anyhow::{Context, Result, bail};
use std::{
    collections::HashSet,
    ffi::CString,
    fs::{self, File},
    io::{Read, Seek},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

/// The most an appliance archive may declare across all extracted files. Tar
/// entries state their expanded size up front, so a small archive cannot trick
/// the extractor into writing unbounded data.
const EXTRACTION_LIMIT: u64 = 2 * 1024 * 1024 * 1024 * 1024;
fn relative(value: &str) -> Result<&Path> {
    let path = Path::new(value);
    if value.contains(['\\', ':', '\0'])
        || path.as_os_str().is_empty()
        || path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        bail!("The appliance references a file outside its folder.");
    }
    Ok(path)
}

pub(crate) fn contained(base: &Path, value: &str) -> Result<PathBuf> {
    let decoded = percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .context("The appliance contains an invalid file name.")?;
    contained_literal(base, &decoded)
}

pub(super) fn contained_literal(base: &Path, value: &str) -> Result<PathBuf> {
    let base = base.canonicalize()?;
    let path = base
        .join(relative(value)?)
        .canonicalize()
        .context("An appliance disk or referenced file is missing.")?;
    if !path.starts_with(base) || !path.is_file() {
        bail!("The appliance references a file outside its folder.");
    }
    Ok(path)
}

pub(crate) fn extract(
    source: &Path,
    folder: &Path,
    progress: &crate::backend::progress::Reporter,
) -> Result<Vec<PathBuf>> {
    let mut file = File::open(source).context("Could not open the OVA file.")?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic).context("The OVA file is empty.")?;
    let gzip = magic == [0x1f, 0x8b];
    file.rewind()?;
    let total = file.metadata()?.len();
    // Tar headers declare each file's true expanded size, so total them before
    // extracting to keep a compressed archive from filling the destination disk.
    let opened = || File::open(source).context("Could not open the OVA file.");
    let declared = if gzip {
        declared_bytes(flate2::read::GzDecoder::new(opened()?))?
    } else {
        declared_bytes(opened()?)?
    };
    if declared > EXTRACTION_LIMIT {
        bail!("The OVA archive extracts to more than 2 TiB of files.");
    }
    if available_bytes(folder).is_some_and(|free| declared > free) {
        bail!(
            "The appliance is larger than the free space in the destination folder. Check available disk space."
        );
    }
    let file = ArchiveProgress {
        file,
        total,
        consumed: 0,
        last: 0,
        progress: progress.clone(),
    };
    progress.update("Extracting archive", Some(0));
    let reader: Box<dyn Read> = if gzip {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut archive = tar::Archive::new(reader);
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for entry in archive.entries().context("Choose a valid OVA archive.")? {
        let mut entry = entry.context("The OVA archive is damaged.")?;
        let path = entry.path().context("An archive file name is invalid.")?.into_owned();
        if path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
            bail!("The OVA archive contains an unsafe path.");
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            fs::create_dir_all(folder.join(&path))?;
            continue;
        }
        if !kind.is_file() {
            bail!("The OVA archive contains an unsupported link or special file.");
        }
        let destination = folder.join(&path);
        if !seen.insert(destination.clone()) {
            bail!("The OVA archive contains duplicate file names.");
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        // Ignore archived permissions, ownership, and executability.
        let mut output = fs::OpenOptions::new().write(true).create_new(true).open(&destination)?;
        std::io::copy(&mut entry, &mut output)
            .context("Could not extract the appliance. Check available disk space.")?;
        files.push(destination);
    }
    Ok(files)
}

/// Sums the expanded sizes the tar headers declare, before anything is written.
fn declared_bytes(reader: impl Read) -> Result<u64> {
    let mut archive = tar::Archive::new(reader);
    let mut declared = 0u64;
    for entry in archive.entries().context("Choose a valid OVA archive.")? {
        let size = entry
            .context("The OVA archive is damaged.")?
            .header()
            .entry_size()
            .context("The OVA archive is damaged.")?;
        declared = declared.checked_add(size).context("The OVA archive is too large.")?;
    }
    Ok(declared)
}

/// Free space on the filesystem holding `folder`, when the query succeeds.
fn available_bytes(folder: &Path) -> Option<u64> {
    let path = CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(path.as_ptr(), &mut stats) } == 0)
        .then(|| stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// Count source bytes, so gzip extraction reports compressed bytes consumed
/// instead of comparing expanded disk sizes to the archive length.
struct ArchiveProgress {
    file: File,
    total: u64,
    consumed: u64,
    last: u8,
    progress: crate::backend::progress::Reporter,
}
impl Read for ArchiveProgress {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        self.consumed += n as u64;
        let percent =
            self.consumed.saturating_mul(100).checked_div(self.total).unwrap_or(0).min(100) as u8;
        if self.last != percent {
            self.last = percent;
            self.progress.update("Extracting archive", Some(percent));
        }
        Ok(n)
    }
}
