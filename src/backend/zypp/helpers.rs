use std::ffi::{CStr, CString, c_char, c_int, c_void};

use serde::de::DeserializeOwned;

use super::saku_string_free;
use crate::backend::{ConflictResolver, Event, EventSink, KeyTrust, ResolverProblem, SigningKey};
use crate::error::{Error, Result};

pub(super) fn cstring(value: &str) -> Result<CString> {
    CString::new(value)
        .map_err(|_| Error::Backend("argument contains an interior NUL byte".to_string()))
}

pub(super) struct SinkForwarder<'a> {
    sink: *mut (dyn EventSink + 'a),
    lock: std::sync::Mutex<()>,
}

impl<'a> SinkForwarder<'a> {
    pub(super) fn new(sink: &'a mut dyn EventSink) -> Self {
        Self {
            sink: sink as *mut (dyn EventSink + 'a),
            lock: std::sync::Mutex::new(()),
        }
    }
}

pub(super) struct ConflictForwarder<'a> {
    pub(super) conflicts: &'a mut dyn ConflictResolver,
}

/// Trampoline from the C++ resolver into Rust's interactive conflict handler.
pub(super) unsafe extern "C" fn conflict_callback(
    json: *const c_char,
    userdata: *mut c_void,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if json.is_null() || userdata.is_null() {
            return -1;
        }

        let forwarder = unsafe { &mut *(userdata as *mut ConflictForwarder<'static>) };
        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
        let Ok(problem) = serde_json::from_str::<ResolverProblem>(&text) else {
            return -1;
        };

        match forwarder.conflicts.choose(&problem) {
            Ok(Some(index)) if index < problem.solutions.len() => index as c_int,
            _ => -1,
        }
    }))
    .unwrap_or(-1)
}

/// Trampoline from the C++ bridge for signing-key decisions.
pub(super) unsafe extern "C" fn key_callback(json: *const c_char, userdata: *mut c_void) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if json.is_null() || userdata.is_null() {
            return 0;
        }

        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
        let Ok(key) = serde_json::from_str::<SigningKey>(&text) else {
            return 0;
        };

        let forwarder = unsafe { &*(userdata as *const SinkForwarder<'_>) };
        let _guard = forwarder
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sink = unsafe { &mut *forwarder.sink };
        match sink.ask_key_trust(&key) {
            KeyTrust::Reject => 0,
            KeyTrust::Temporarily => 1,
            KeyTrust::Always => 2,
        }
    }))
    .unwrap_or(0)
}

/// Trampoline from the C++ bridge into the Rust `EventSink`.
///
/// The bridge invokes this synchronously for the duration of the libzypp
/// operation, so the sink behind `userdata` is valid for the whole callback.
/// Progress and key callbacks may arrive from different threads; the shared
/// lock keeps access to the sink exclusive.
pub(super) unsafe extern "C" fn progress_callback(
    kind: c_int,
    json: *const c_char,
    userdata: *mut c_void,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if json.is_null() || userdata.is_null() {
            return;
        }

        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy();
        let Ok(value) = serde_json::from_str::<ProgressPayload<'_>>(&text) else {
            return;
        };

        let forwarder = unsafe { &*(userdata as *const SinkForwarder<'_>) };
        let _guard = forwarder
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sink = unsafe { &mut *forwarder.sink };

        match kind {
            2 => {
                let percent = value.percent.unwrap_or(0).min(100) as u8;
                let received = value.received.unwrap_or(0);
                let total = value.total.unwrap_or(0);
                if total > 0 || received > 0 {
                    sink.emit(&Event::DownloadProgress {
                        percent,
                        received,
                        total,
                    });
                }
            }
            5 => {
                if let Some(file) = &value.file {
                    sink.emit(&Event::DownloadFileStarted {
                        name: file.to_string(),
                    });
                }
            }
            6 => {
                if let Some(file) = &value.file {
                    sink.emit(&Event::DownloadFileFinished {
                        name: file.to_string(),
                    });
                }
            }
            3 => {
                let percent = value.percent.unwrap_or(0).min(100) as u8;
                let current = value.current.unwrap_or(0) as usize;
                let total = value.total.unwrap_or(0) as usize;
                let name = value.name.as_deref().unwrap_or("").to_string();
                sink.emit(&Event::InstallProgress {
                    percent,
                    current,
                    total,
                    name,
                });
            }
            4 => {
                let percent = value.percent.unwrap_or(0).min(100) as u8;
                let current = value.current.unwrap_or(0) as usize;
                let total = value.total.unwrap_or(0) as usize;
                let name = value.name.as_deref().unwrap_or("").to_string();
                sink.emit(&Event::RemoveProgress {
                    percent,
                    current,
                    total,
                    name,
                });
            }
            _ => {}
        }
    }));
}

#[derive(serde::Deserialize)]
pub(super) struct ProgressPayload<'a> {
    #[serde(default)]
    percent: Option<u64>,
    #[serde(default)]
    received: Option<u64>,
    #[serde(default)]
    total: Option<u64>,
    #[serde(default, borrow)]
    file: Option<std::borrow::Cow<'a, str>>,
    #[serde(default)]
    current: Option<u64>,
    #[serde(default, borrow)]
    name: Option<std::borrow::Cow<'a, str>>,
}

pub(super) fn cstring_vec(values: &[String]) -> Result<(Vec<CString>, Vec<*const c_char>)> {
    let owned: Vec<CString> = values
        .iter()
        .map(|value| cstring(value))
        .collect::<Result<_>>()?;
    let pointers = owned.iter().map(|value| value.as_ptr()).collect();
    Ok((owned, pointers))
}

pub(super) fn derive_alias(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or_default();
    let alias = last.strip_suffix(".repo").unwrap_or(last);
    if alias.is_empty() {
        "repo".to_string()
    } else {
        alias.to_string()
    }
}

pub(super) fn parse_output<T: DeserializeOwned>(
    output: *mut c_char,
    error: *mut c_char,
) -> Result<T> {
    let text = take_output(output, error)?;
    serde_json::from_str(&text).map_err(Into::into)
}

pub(super) fn take_output(output: *mut c_char, error: *mut c_char) -> Result<String> {
    if output.is_null() {
        return Err(unsafe { take_error(error) });
    }
    unsafe { take_c_string(output) }
        .ok_or_else(|| Error::Backend("libzypp bridge returned an empty response".into()))
}

/// Takes ownership of a string returned by the bridge and frees it.
unsafe fn take_c_string(value: *mut c_char) -> Option<String> {
    if value.is_null() {
        return None;
    }

    let text = unsafe { CStr::from_ptr(value) }
        .to_string_lossy()
        .into_owned();
    unsafe { saku_string_free(value) };
    Some(text)
}

pub(super) const BRIDGE_ERROR_PREFIX: &str = "[saku:";

/// Classifies structured errors returned by the C++ bridge. The bridge encodes
/// the error category as a stable machine-readable prefix and keeps the human
/// diagnostic after it. Plain messages from older bridges are classified by
/// their stable internal prefixes as a fallback.
pub(super) fn classify_bridge_error(message: String) -> Error {
    if let Some(rest) = message.strip_prefix(BRIDGE_ERROR_PREFIX)
        && let Some((kind, body)) = rest.split_once("] ")
    {
        let body = body.to_string();
        return match kind {
            "not-found" => Error::NotFound(body),
            "repo-not-found" => Error::InvalidArgs(body),
            "already-exists" => Error::AlreadyExists(body),
            "invalid-args" => Error::InvalidArgs(body),
            "zypp" => Error::Zypp(body),
            "commit" => Error::CommitFailed(body),
            "privileges" => Error::Privileges(body),
            "no-repos" => Error::NoRepos(body),
            _ => Error::Backend(message),
        };
    }
    if message.starts_with("package/capability not found")
        || message.starts_with("package not found: ")
        || message.starts_with("patch not found: ")
        || message.starts_with("source package not found: ")
        || message.starts_with("package/capability has no installable candidate")
        || message.starts_with("patch has no installable candidate")
        || message.starts_with("source package has no installable candidate")
    {
        return Error::NotFound(message);
    }
    if message.starts_with("repository not found: ")
        || message.starts_with("repository excluded by --repo: ")
        || message.starts_with("service not found: ")
        || message.starts_with("service alias is required")
        || message.starts_with("service URL is required")
        || message.starts_with("invalid capability: ")
        || message.starts_with("capability must not be empty")
    {
        return Error::InvalidArgs(message);
    }
    if message.starts_with("service already exists: ") {
        return Error::AlreadyExists(message);
    }
    if message.starts_with("dependency resolution failed") {
        return Error::Zypp(message);
    }
    if message.starts_with("transaction commit failed") {
        return Error::CommitFailed(message);
    }
    Error::Backend(message)
}

pub(super) unsafe fn take_error(error: *mut c_char) -> Error {
    match unsafe { take_c_string(error) } {
        Some(message) => classify_bridge_error(message),
        None => Error::Backend("libzypp bridge failed without an error message".to_string()),
    }
}
