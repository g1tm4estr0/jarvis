// src/skills/path_guard.rs
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use cap_std::ambient_authority;
use cap_std::fs::{Dir, File as CapFile, Metadata as CapMetadata, OpenOptions as CapOpenOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::skills::workspace_types::{
    AllowedRootSpec, FileCapabilityKind, WorkspaceSkillError,
};

pub const WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// Аппаратный идентификатор открытого дескриптора файла для защиты от TOCTOU (п. 2 `11.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHandleIdentity {
    pub volume_serial: u64,
    pub file_index: u128,
    pub size_bytes: u64,
    pub is_reparse_point: bool,
}

/// Проверенный и разрешённый путь внутри рабочего корня с открытым родительским `cap_std::fs::Dir`.
#[derive(Debug)]
pub struct VerifiedWorkspacePath {
    pub root_id: String,
    pub canonical_root: PathBuf,
    pub relative_path: PathBuf,
    pub normalized_relative_str: String,
    pub display_full_path: String,
    pub sensitive_read: bool,
    pub max_file_bytes: usize,
    pub parent_dir: Dir,
    pub file_name: String,
}

/// Реестр разрешённых рабочих корней и страж путей (п. 1–2 `11.md`).
#[derive(Debug, Clone)]
pub struct WorkspacePathGuard {
    roots: BTreeMap<String, AllowedRootSpec>,
}

impl WorkspacePathGuard {
    pub fn new(roots: Vec<AllowedRootSpec>) -> Result<Self, WorkspaceSkillError> {
        let mut map = BTreeMap::new();
        for mut spec in roots {
            let root_id = spec.root_id.trim().to_string();
            if root_id.is_empty() {
                return Err(WorkspaceSkillError::PathViolation {
                    path: spec.path.display().to_string(),
                    reason: "root_id cannot be empty".to_string(),
                });
            }
            if spec.path.exists() {
                let symlink_meta = fs::symlink_metadata(&spec.path).map_err(|e| {
                    WorkspaceSkillError::Io {
                        path: spec.path.display().to_string(),
                        reason: e.to_string(),
                    }
                })?;
                if is_std_metadata_reparse_or_symlink(&symlink_meta) {
                    return Err(WorkspaceSkillError::ReparsePointBlocked {
                        path: spec.path.display().to_string(),
                    });
                }
                if let Ok(canon) = dunce::canonicalize(&spec.path) {
                    spec.path = canon;
                }
            }
            map.insert(root_id, spec);
        }
        Ok(Self { roots: map })
    }

    pub fn get_root(&self, root_id: &str) -> Result<&AllowedRootSpec, WorkspaceSkillError> {
        self.roots
            .get(root_id.trim())
            .ok_or_else(|| WorkspaceSkillError::UnknownRoot {
                root_id: root_id.to_string(),
            })
    }

    pub fn roots(&self) -> &BTreeMap<String, AllowedRootSpec> {
        &self.roots
    }

    /// Проверяет право `required_op` на корне и открывает родительский каталог целевого файла
    /// пошагово через дескрипторы `cap_std::fs::Dir` без перехода по симлинкам/reparse points.
    pub fn resolve_file_in_root(
        &self,
        root_id: &str,
        raw_user_path: &str,
        required_op: FileCapabilityKind,
        create_missing_parent_dirs: bool,
    ) -> Result<VerifiedWorkspacePath, WorkspaceSkillError> {
        let spec = self.get_root(root_id)?;
        if !spec.allowed_ops.contains(&required_op) {
            return Err(WorkspaceSkillError::CapabilityNotAllowedOnRoot {
                root_id: spec.root_id.clone(),
                capability: required_op,
            });
        }

        let root_symlink_meta =
            fs::symlink_metadata(&spec.path).map_err(|e| WorkspaceSkillError::Io {
                path: spec.path.display().to_string(),
                reason: format!("allowed root is inaccessible: {e}"),
            })?;
        if is_std_metadata_reparse_or_symlink(&root_symlink_meta) {
            return Err(WorkspaceSkillError::ReparsePointBlocked {
                path: spec.path.display().to_string(),
            });
        }

        let canonical_root =
            dunce::canonicalize(&spec.path).map_err(|e| WorkspaceSkillError::Io {
                path: spec.path.display().to_string(),
                reason: format!("failed to canonicalize root: {e}"),
            })?;

        let segments = normalize_and_validate_segments(&canonical_root, raw_user_path, false)?;
        let (parent_segments, leaf_name) = segments.split_at(segments.len() - 1);
        let file_name = leaf_name[0].clone();

        let root_dir =
            Dir::open_ambient_dir(&canonical_root, ambient_authority()).map_err(|e| {
                WorkspaceSkillError::Io {
                    path: canonical_root.display().to_string(),
                    reason: format!("cap_std open_ambient_dir failed: {e}"),
                }
            })?;

        let mut current_dir = root_dir;
        let mut accumulated_rel = PathBuf::new();

        for seg in parent_segments {
            accumulated_rel.push(seg);
            match current_dir.symlink_metadata(seg) {
                Ok(meta) => {
                    if is_cap_metadata_reparse_or_symlink(&meta) {
                        return Err(WorkspaceSkillError::ReparsePointBlocked {
                            path: dunce::simplified(&canonical_root.join(&accumulated_rel))
                                .display()
                                .to_string(),
                        });
                    }
                    if !meta.is_dir() {
                        return Err(WorkspaceSkillError::PathViolation {
                            path: accumulated_rel.display().to_string(),
                            reason: "intermediate component is not a directory".to_string(),
                        });
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if create_missing_parent_dirs {
                        current_dir.create_dir(seg).map_err(|e| WorkspaceSkillError::Io {
                            path: accumulated_rel.display().to_string(),
                            reason: format!("failed to create directory '{seg}': {e}"),
                        })?;
                    } else {
                        return Err(WorkspaceSkillError::PathViolation {
                            path: accumulated_rel.display().to_string(),
                            reason: format!("parent directory '{seg}' does not exist"),
                        });
                    }
                }
                Err(err) => {
                    return Err(WorkspaceSkillError::Io {
                        path: accumulated_rel.display().to_string(),
                        reason: err.to_string(),
                    });
                }
            }

            current_dir = current_dir
                .open_dir(seg)
                .map_err(|e| WorkspaceSkillError::Io {
                    path: accumulated_rel.display().to_string(),
                    reason: format!("failed to open directory handle '{seg}': {e}"),
                })?;
        }

        // Проверяем конечный элемент через symlink_metadata в открытом родительском дескрипторе
        if let Ok(leaf_meta) = current_dir.symlink_metadata(&file_name) {
            if is_cap_metadata_reparse_or_symlink(&leaf_meta) {
                return Err(WorkspaceSkillError::ReparsePointBlocked {
                    path: dunce::simplified(
                        &canonical_root.join(&accumulated_rel).join(&file_name),
                    )
                    .display()
                    .to_string(),
                });
            }
            if leaf_meta.is_dir() {
                return Err(WorkspaceSkillError::PathViolation {
                    path: raw_user_path.to_string(),
                    reason: "target points to a directory, expected a file".to_string(),
                });
            }
        }

        let mut relative_path = accumulated_rel;
        relative_path.push(&file_name);
        let normalized_relative_str = segments.join("/");
        let full_joined = canonical_root.join(&relative_path);
        let display_full_path = dunce::simplified(&full_joined).display().to_string();

        Ok(VerifiedWorkspacePath {
            root_id: spec.root_id.clone(),
            canonical_root,
            relative_path,
            normalized_relative_str,
            display_full_path,
            sensitive_read: spec.sensitive_read,
            max_file_bytes: spec.max_file_bytes,
            parent_dir: current_dir,
            file_name,
        })
    }

    /// Проверяет и открывает подкаталог внутри разрешённого root (включая `.` / пустой путь для самого корня).
    pub fn resolve_directory_in_root(
        &self,
        root_id: &str,
        raw_subpath: &str,
        required_op: FileCapabilityKind,
    ) -> Result<(AllowedRootSpec, PathBuf, PathBuf, Dir), WorkspaceSkillError> {
        let spec = self.get_root(root_id)?.clone();
        if !spec.allowed_ops.contains(&required_op) {
            return Err(WorkspaceSkillError::CapabilityNotAllowedOnRoot {
                root_id: spec.root_id.clone(),
                capability: required_op,
            });
        }
        let root_meta =
            fs::symlink_metadata(&spec.path).map_err(|e| WorkspaceSkillError::Io {
                path: spec.path.display().to_string(),
                reason: e.to_string(),
            })?;
        if is_std_metadata_reparse_or_symlink(&root_meta) {
            return Err(WorkspaceSkillError::ReparsePointBlocked {
                path: spec.path.display().to_string(),
            });
        }
        let canonical_root =
            dunce::canonicalize(&spec.path).map_err(|e| WorkspaceSkillError::Io {
                path: spec.path.display().to_string(),
                reason: e.to_string(),
            })?;
        let segments = normalize_and_validate_segments(&canonical_root, raw_subpath, true)?;
        let mut dir = Dir::open_ambient_dir(&canonical_root, ambient_authority()).map_err(|e| {
            WorkspaceSkillError::Io {
                path: canonical_root.display().to_string(),
                reason: e.to_string(),
            }
        })?;
        let mut rel = PathBuf::new();
        for seg in &segments {
            rel.push(seg);
            let meta = dir
                .symlink_metadata(seg)
                .map_err(|e| WorkspaceSkillError::Io {
                    path: rel.display().to_string(),
                    reason: e.to_string(),
                })?;
            if is_cap_metadata_reparse_or_symlink(&meta) {
                return Err(WorkspaceSkillError::ReparsePointBlocked {
                    path: dunce::simplified(&canonical_root.join(&rel))
                        .display()
                        .to_string(),
                });
            }
            if !meta.is_dir() {
                return Err(WorkspaceSkillError::PathViolation {
                    path: rel.display().to_string(),
                    reason: "target is not a directory".to_string(),
                });
            }
            dir = dir.open_dir(seg).map_err(|e| WorkspaceSkillError::Io {
                path: rel.display().to_string(),
                reason: e.to_string(),
            })?;
        }
        Ok((spec, canonical_root, rel, dir))
    }
}

/// Читает существующий файл через открытый дескриптор родительского каталога со сверкой TOCTOU.
pub fn read_verified_utf8_file(
    verified: &VerifiedWorkspacePath,
) -> Result<(String, String, FileHandleIdentity), WorkspaceSkillError> {
    let pre_meta = verified
        .parent_dir
        .symlink_metadata(&verified.file_name)
        .map_err(|e| WorkspaceSkillError::Io {
            path: verified.display_full_path.clone(),
            reason: e.to_string(),
        })?;
    if is_cap_metadata_reparse_or_symlink(&pre_meta) {
        return Err(WorkspaceSkillError::ReparsePointBlocked {
            path: verified.display_full_path.clone(),
        });
    }
    if pre_meta.len() > verified.max_file_bytes as u64 {
        return Err(WorkspaceSkillError::FileTooLarge {
            path: verified.display_full_path.clone(),
            size_bytes: pre_meta.len(),
            max_bytes: verified.max_file_bytes,
        });
    }

    let mut file = verified
        .parent_dir
        .open_with(&verified.file_name, CapOpenOptions::new().read(true))
        .map_err(|e| WorkspaceSkillError::Io {
            path: verified.display_full_path.clone(),
            reason: e.to_string(),
        })?;

    let id_before = inspect_open_file_identity(&file, &verified.display_full_path)?;
    if id_before.is_reparse_point {
        return Err(WorkspaceSkillError::ReparsePointBlocked {
            path: verified.display_full_path.clone(),
        });
    }

    let mut bytes = Vec::with_capacity(pre_meta.len() as usize);
    file.read_to_end(&mut bytes)
        .map_err(|e| WorkspaceSkillError::Io {
            path: verified.display_full_path.clone(),
            reason: e.to_string(),
        })?;

    if bytes.len() > verified.max_file_bytes {
        return Err(WorkspaceSkillError::FileTooLarge {
            path: verified.display_full_path.clone(),
            size_bytes: bytes.len() as u64,
            max_bytes: verified.max_file_bytes,
        });
    }

    let post_meta = verified
        .parent_dir
        .symlink_metadata(&verified.file_name)
        .map_err(|e| WorkspaceSkillError::ToctouOrBaseMismatch {
            path: verified.display_full_path.clone(),
            reason: format!("file vanished or changed during read: {e}"),
        })?;
    if is_cap_metadata_reparse_or_symlink(&post_meta) {
        return Err(WorkspaceSkillError::ReparsePointBlocked {
            path: verified.display_full_path.clone(),
        });
    }
    let id_after = inspect_open_file_identity(&file, &verified.display_full_path)?;
    if id_before != id_after || post_meta.len() != bytes.len() as u64 {
        return Err(WorkspaceSkillError::ToctouOrBaseMismatch {
            path: verified.display_full_path.clone(),
            reason: "file handle identity or length changed during read".to_string(),
        });
    }

    if bytes.contains(&0) {
        return Err(WorkspaceSkillError::BinaryFileRejected {
            path: verified.display_full_path.clone(),
        });
    }
    let text = String::from_utf8(bytes).map_err(|_| WorkspaceSkillError::BinaryFileRejected {
        path: verified.display_full_path.clone(),
    })?;
    let sha = sha256_bytes_hex(text.as_bytes());
    Ok((text, sha, id_after))
}

pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub fn is_std_metadata_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

pub fn is_cap_metadata_reparse_or_symlink(meta: &CapMetadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        if (meta.file_attributes() & WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

pub fn inspect_open_file_identity(
    file: &CapFile,
    display_path: &str,
) -> Result<FileHandleIdentity, WorkspaceSkillError> {
    let std_file = file
        .try_clone()
        .map_err(|e| WorkspaceSkillError::Io {
            path: display_path.to_string(),
            reason: e.to_string(),
        })?
        .into_std();

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };

        let raw = std_file.as_raw_handle();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `raw` — валидный открытый дескриптор `std::fs::File`, `info` инициализирован.
        unsafe {
            GetFileInformationByHandle(HANDLE(raw), &mut info).map_err(|e| {
                WorkspaceSkillError::Io {
                    path: display_path.to_string(),
                    reason: format!("GetFileInformationByHandle failed: {e}"),
                }
            })?;
        }
        let file_index = ((info.nFileIndexHigh as u128) << 32) | (info.nFileIndexLow as u128);
        let size_bytes = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
        let is_reparse = (info.dwFileAttributes & WINDOWS_FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        Ok(FileHandleIdentity {
            volume_serial: info.dwVolumeSerialNumber as u64,
            file_index,
            size_bytes,
            is_reparse_point: is_reparse,
        })
    }

    #[cfg(not(windows))]
    {
        let meta = std_file.metadata().map_err(|e| WorkspaceSkillError::Io {
            path: display_path.to_string(),
            reason: e.to_string(),
        })?;
        Ok(FileHandleIdentity {
            volume_serial: 0,
            file_index: meta.len() as u128,
            size_bytes: meta.len(),
            is_reparse_point: meta.file_type().is_symlink(),
        })
    }
}

fn normalize_and_validate_segments(
    canonical_root: &Path,
    raw_user_path: &str,
    allow_empty_for_root: bool,
) -> Result<Vec<String>, WorkspaceSkillError> {
    let trimmed = raw_user_path.trim();
    if trimmed.is_empty() || trimmed == "." {
        if allow_empty_for_root {
            return Ok(Vec::new());
        }
        return Err(WorkspaceSkillError::PathViolation {
            path: raw_user_path.to_string(),
            reason: "file path cannot be empty or '.'".to_string(),
        });
    }
    if trimmed.contains('\0')
        || trimmed
            .chars()
            .any(|c| c.is_control() && c != '\t')
    {
        return Err(WorkspaceSkillError::PathViolation {
            path: raw_user_path.to_string(),
            reason: "path contains NUL or control characters".to_string(),
        });
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(WorkspaceSkillError::PathViolation {
            path: raw_user_path.to_string(),
            reason: "UNC and device paths (\\\\?\\, \\\\.\\) are forbidden".to_string(),
        });
    }

    // Если передан абсолютный путь — проверяем, что он лежит строго внутри canonical_root
    let candidate_path = Path::new(trimmed);
    let relative_source: PathBuf = if candidate_path.is_absolute()
        || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':')
    {
        let simplified_root = dunce::simplified(canonical_root);
        let simplified_cand = dunce::simplified(candidate_path);
        let root_comps: Vec<String> = simplified_root
            .components()
            .map(|c| c.as_os_str().to_string_lossy().nfc().collect::<String>())
            .collect();
        let cand_comps: Vec<String> = simplified_cand
            .components()
            .map(|c| c.as_os_str().to_string_lossy().nfc().collect::<String>())
            .collect();

        if cand_comps.len() < root_comps.len() {
            return Err(WorkspaceSkillError::PathViolation {
                path: raw_user_path.to_string(),
                reason: "absolute path is outside of allowed root".to_string(),
            });
        }
        for (r, c) in root_comps.iter().zip(cand_comps.iter()) {
            if !r.eq_ignore_ascii_case(c) && r.to_lowercase() != c.to_lowercase() {
                return Err(WorkspaceSkillError::PathViolation {
                    path: raw_user_path.to_string(),
                    reason: "absolute path does not match allowed root prefix".to_string(),
                });
            }
        }
        let mut rel = PathBuf::new();
        for extra in &cand_comps[root_comps.len()..] {
            rel.push(extra);
        }
        rel
    } else {
        PathBuf::from(trimmed.replace('\\', "/"))
    };

    let mut segments = Vec::new();
    for comp in relative_source.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(WorkspaceSkillError::PathViolation {
                    path: raw_user_path.to_string(),
                    reason: "parent directory traversal ('..') or root escape is forbidden"
                        .to_string(),
                });
            }
            Component::Normal(os_seg) => {
                let seg = os_seg.to_string_lossy().nfc().collect::<String>();
                validate_single_segment(&seg, raw_user_path)?;
                segments.push(seg);
            }
        }
    }

    if segments.is_empty() && !allow_empty_for_root {
        return Err(WorkspaceSkillError::PathViolation {
            path: raw_user_path.to_string(),
            reason: "resolved relative path is empty".to_string(),
        });
    }
    Ok(segments)
}

fn validate_single_segment(seg: &str, full_path: &str) -> Result<(), WorkspaceSkillError> {
    if seg.is_empty() || seg == "." || seg == ".." {
        return Err(WorkspaceSkillError::PathViolation {
            path: full_path.to_string(),
            reason: "invalid empty or dot segment".to_string(),
        });
    }
    if seg.ends_with('.') || seg.ends_with(' ') {
        return Err(WorkspaceSkillError::PathViolation {
            path: full_path.to_string(),
            reason: "Windows path segment cannot end with a dot or space".to_string(),
        });
    }
    if seg.contains(':') {
        return Err(WorkspaceSkillError::PathViolation {
            path: full_path.to_string(),
            reason: "Windows Alternate Data Streams (':') are forbidden".to_string(),
        });
    }
    if seg.contains('~') {
        return Err(WorkspaceSkillError::PathViolation {
            path: full_path.to_string(),
            reason: "Windows 8.3 short file name aliases ('~') are forbidden".to_string(),
        });
    }
    let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(WorkspaceSkillError::PathViolation {
            path: full_path.to_string(),
            reason: format!("reserved Windows device name '{stem}' is forbidden"),
        });
    }
    Ok(())
}