<!-- docs/api_notes/windows-job-objects.md -->
# Выписка API: `windows` (Job Objects, FileSystem, Security), `cap-std`, `dunce`, `ignore`

Закреплённые версии в `Cargo.toml` (Этап 11):
- `windows = "0.58.0"` (features: `Win32_Foundation`, `Win32_Security`, `Win32_Storage_FileSystem`, `Win32_System_JobObjects`, `Win32_System_Threading`)
- `cap-std = "3.4.1"`
- `dunce = "1.0.5"`
- `ignore = "0.4.23"`

## 1. `windows::Win32::System::JobObjects` (`windows 0.58.0`)

Источник: `https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/JobObjects/index.html`

### Функции управления Job Object
```rust
use windows::core::{PCWSTR, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicUIRestrictions,
    JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECTINFOCLASS, JOBOBJECT_BASIC_LIMIT_INFORMATION,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_JOB_TIME, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
    JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
    JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
};

// 1. Создание неименованного Job Object:
pub unsafe fn CreateJobObjectW<P0>(
    lpjobattributes: Option<*const SECURITY_ATTRIBUTES>,
    lpname: P0,
) -> Result<HANDLE>
where
    P0: windows::core::Param<PCWSTR>;
// Вызов: CreateJobObjectW(None, PCWSTR::null())?

// 2. Установка лимитов Job Object:
pub unsafe fn SetInformationJobObject(
    hjob: HANDLE,
    jobobjectinformationclass: JOBOBJECTINFOCLASS,
    lpjobobjectinformation: *const core::ffi::c_void,
    cbjobobjectinformationlength: u32,
) -> Result<()>;

// 3. Привязка процесса к Job Object:
pub unsafe fn AssignProcessToJobObject(
    hjob: HANDLE,
    hprocess: HANDLE,
) -> Result<()>;

// 4. Принудительное завершение всех процессов в Job Object:
pub unsafe fn TerminateJobObject(
    hjob: HANDLE,
    uexitcode: u32,
) -> Result<()>;

Структуры лимитов (#[repr(C)])
Примечание по feature-гейтингу: JOBOBJECT_EXTENDED_LIMIT_INFORMATION включает поле IoInfo: IO_COUNTERS, поэтому в Cargo.toml обязательно требуется feature "Win32_System_Threading".

Rust
#[repr(C)]
pub struct JOBOBJECT_BASIC_LIMIT_INFORMATION {
    pub PerProcessUserTimeLimit: i64, // 100-ns ticks
    pub PerJobUserTimeLimit: i64,     // 100-ns ticks
    pub LimitFlags: JOB_OBJECT_LIMIT,
    pub MinimumWorkingSetSize: usize,
    pub MaximumWorkingSetSize: usize,
    pub ActiveProcessLimit: u32,
    pub Affinity: usize,
    pub PriorityClass: u32,
    pub SchedulingClass: u32,
}

#[repr(C)]
pub struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
    pub BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION,
    pub IoInfo: IO_COUNTERS,
    pub ProcessMemoryLimit: usize,
    pub JobMemoryLimit: usize,
    pub PeakProcessMemoryUsed: usize,
    pub PeakJobMemoryUsed: usize,
}
2. Проверка Reparse Points и идентичности дескриптора (windows::Win32::Storage::FileSystem)
Источник: https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/Storage/FileSystem/fn.GetFileInformationByHandle.html

В std::os::windows::fs::MetadataExt:

metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 (0x0000_0400) выявляет симлинки, NTFS junctions и mount points на symlink_metadata (без перехода по ссылке).

Для сверки открытого File против TOCTOU (подмены между проверкой и открытием) вызывается GetFileInformationByHandle:

Rust
use windows::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
};
// Поля BY_HANDLE_FILE_INFORMATION:
// dwFileAttributes: u32, dwVolumeSerialNumber: u32,
// nFileSizeHigh: u32, nFileSizeLow: u32,
// nFileIndexHigh: u32, nFileIndexLow: u32
3. cap-std = "3.4.1" (cap_std::fs::Dir)
Источник: https://docs.rs/cap-std/latest/cap_std/fs/struct.Dir.html

Открытие разрешённого рабочего корня:Dir::open_ambient_dir(root_path, cap_std::ambient_authority()) -> std::io::Result<Dir>

Handle-relative операции внутри открытого Dir:

dir.symlink_metadata(rel_path) -> io::Result<cap_std::fs::Metadata>

dir.open(rel_path) -> io::Result<cap_std::fs::File>

dir.open_with(rel_path, &OpenOptions) -> io::Result<cap_std::fs::File>

dir.open_dir(rel_path) -> io::Result<Dir>

dir.create_dir_all(rel_path) -> io::Result<()>

dir.rename(from_rel, &dir, to_rel) -> io::Result<()>

dir.remove_file(rel_path) -> io::Result<()>

4. dunce = "1.0.5" и ignore = "0.4.23"
Источники:

https://docs.rs/dunce/latest/dunce/fn.simplified.html

dunce::simplified(path: &Path) -> &Path — убирает префикс \\?\ для человекочитаемого отображения в UI и карточках подтверждения, сохраняя безопасность для зарезервированных имён Windows.

dunce::canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf>.

https://docs.rs/ignore/latest/ignore/struct.WalkBuilder.html

WalkBuilder::new(root_path).follow_links(false).max_depth(Some(depth)).max_filesize(Some(bytes)).git_ignore(true).hidden(true).build() — детерминированный обход дерева с учётом .gitignore без перехода по симлинкам и junctions.