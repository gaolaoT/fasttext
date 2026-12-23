use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::WatchResult;

/// Snapshot of the NTFS USN Journal header.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct UsnJournalInfo {
    pub journal_id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
}

/// Result of polling the NTFS USN Journal for incremental changes.
#[derive(Debug, Clone)]
pub enum UsnPollResult {
    /// Incremental events read successfully; persist `next_usn` after committing.
    Changes {
        journal_id: u64,
        next_usn: i64,
        changed_file_names: Vec<(u64, String, u32)>,
    },
    /// Journal ID changed or `last_usn` wrapped past `first_usn`; caller must run a full rescan.
    RescanRequired { reason: String },
    /// Not running on Windows, not an NTFS volume, or insufficient privileges (use `notify` fallback).
    Unavailable { reason: String },
}

/// Windows NTFS USN Journal reader with wrap-around and journal reset detection.
/// Requires an elevated handle to `\\.\<Drive>:` (e.g. `\\.\C:`) on Windows.
pub struct UsnWatcher {
    volume_root: PathBuf,
    journal_id: Option<u64>,
    last_usn: i64,
}

impl UsnWatcher {
    pub fn new(volume_root: impl Into<PathBuf>, journal_id: Option<u64>, last_usn: i64) -> Self {
        Self {
            volume_root: volume_root.into(),
            journal_id,
            last_usn,
        }
    }

    pub fn volume_root(&self) -> &PathBuf {
        &self.volume_root
    }

    #[cfg(windows)]
    pub fn poll(&mut self) -> WatchResult<UsnPollResult> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, OPEN_EXISTING,
        };
        use windows_sys::Win32::System::Ioctl::{
            FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0,
            USN_JOURNAL_DATA_V0, USN_RECORD_V2,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;

        let drive_prefix = extract_drive_device_path(&self.volume_root);
        let wide: Vec<u16> = OsStr::new(&drive_prefix)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            return Ok(UsnPollResult::Unavailable {
                reason: format!("CreateFileW('{drive_prefix}') failed with Win32 error {err} (try Admin or notify fallback)"),
            });
        }

        let mut journal_data: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
        let mut bytes_returned: u32 = 0;

        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_QUERY_USN_JOURNAL,
                std::ptr::null(),
                0,
                &mut journal_data as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 {
            let err = unsafe { GetLastError() };
            unsafe { CloseHandle(handle) };
            if err == ERROR_JOURNAL_NOT_ACTIVE {
                return Ok(UsnPollResult::Unavailable {
                    reason: "NTFS USN Journal is not active on this volume".to_string(),
                });
            }
            return Ok(UsnPollResult::Unavailable {
                reason: format!("FSCTL_QUERY_USN_JOURNAL failed with Win32 error {err}"),
            });
        }

        // Detect journal recreation or USN wrap-around / truncation.
        if let Some(prev_jid) = self.journal_id {
            if prev_jid != journal_data.UsnJournalID {
                unsafe { CloseHandle(handle) };
                self.journal_id = Some(journal_data.UsnJournalID);
                self.last_usn = journal_data.NextUsn;
                return Ok(UsnPollResult::RescanRequired {
                    reason: format!(
                        "USN Journal ID changed ({prev_jid} -> {})",
                        journal_data.UsnJournalID
                    ),
                });
            }
        } else {
            self.journal_id = Some(journal_data.UsnJournalID);
        }

        if self.last_usn < journal_data.FirstUsn {
            unsafe { CloseHandle(handle) };
            self.last_usn = journal_data.NextUsn;
            return Ok(UsnPollResult::RescanRequired {
                reason: format!(
                    "last_usn ({}) fell behind FirstUsn ({}); journal wrapped",
                    self.last_usn, journal_data.FirstUsn
                ),
            });
        }

        let read_data = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: self.last_usn,
            ReasonMask: 0xFFFF_FFFF,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: journal_data.UsnJournalID,
        };

        let mut buffer = vec![0u8; 64 * 1024];
        bytes_returned = 0;

        let read_ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_READ_USN_JOURNAL,
                &read_data as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                buffer.len() as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        let last_err = if read_ok == 0 {
            unsafe { GetLastError() }
        } else {
            0
        };
        unsafe { CloseHandle(handle) };

        if read_ok == 0 {
            if last_err == ERROR_JOURNAL_ENTRY_DELETED {
                self.last_usn = journal_data.NextUsn;
                return Ok(UsnPollResult::RescanRequired {
                    reason: "ERROR_JOURNAL_ENTRY_DELETED: journal entries overwritten".to_string(),
                });
            }
            return Ok(UsnPollResult::Unavailable {
                reason: format!("FSCTL_READ_USN_JOURNAL failed with Win32 error {last_err}"),
            });
        }

        let total_len = bytes_returned as usize;
        if total_len < std::mem::size_of::<i64>() {
            return Ok(UsnPollResult::Changes {
                journal_id: journal_data.UsnJournalID,
                next_usn: self.last_usn,
                changed_file_names: Vec::new(),
            });
        }

        let next_usn = i64::from_le_bytes(buffer[0..8].try_into().unwrap());
        let mut offset = std::mem::size_of::<i64>();
        let mut events = Vec::new();

        while offset + std::mem::size_of::<USN_RECORD_V2>() <= total_len {
            let rec_ptr = unsafe { buffer.as_ptr().add(offset) as *const USN_RECORD_V2 };
            let rec_len = unsafe { (*rec_ptr).RecordLength } as usize;
            if rec_len == 0 || offset + rec_len > total_len {
                break;
            }
            let name_len = unsafe { (*rec_ptr).FileNameLength } as usize;
            let name_off = unsafe { (*rec_ptr).FileNameOffset } as usize;
            if offset + name_off + name_len <= total_len && name_len % 2 == 0 {
                let name_bytes = &buffer[offset + name_off..offset + name_off + name_len];
                let name_u16: Vec<u16> = name_bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let file_name = String::from_utf16_lossy(&name_u16);
                let file_ref = unsafe { (*rec_ptr).FileReferenceNumber };
                let reason = unsafe { (*rec_ptr).Reason };
                events.push((file_ref, file_name, reason));
            }
            offset += rec_len;
        }

        self.last_usn = next_usn;
        Ok(UsnPollResult::Changes {
            journal_id: journal_data.UsnJournalID,
            next_usn,
            changed_file_names: events,
        })
    }

    #[cfg(not(windows))]
    pub fn poll(&mut self) -> WatchResult<UsnPollResult> {
        Ok(UsnPollResult::Unavailable {
            reason: "NTFS USN Journal is only supported on Windows; using notify fallback"
                .to_string(),
        })
    }
}

#[cfg(windows)]
fn extract_drive_device_path(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        format!(r"\\.\{}:", bytes[0] as char)
    } else {
        r"\\.\C:".to_string()
    }
}
