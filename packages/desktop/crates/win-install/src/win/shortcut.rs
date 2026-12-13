//! Shell shortcuts (`.lnk`) that carry the app's AppUserModelID, so Windows groups a window the
//! app opens with the shortcut it was started from: one taskbar button, the shortcut's icon and
//! name, and toasts that name the app.
// Shell links are COM objects; each block says what it relies on.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_ToastActivatorCLSID};
use windows::Win32::System::Com::StructuredStorage::{
    InitPropVariantFromCLSID, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
    STGM_READ, STGM_READWRITE,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SHStrDupW, ShellLink};
use windows::core::{HSTRING, Interface, PCWSTR};

fn com() {
    // SAFETY: joins this thread to COM; a thread already in COM (in either model) keeps its mode,
    // and shell links work in both.
    _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

/// Writes `PKEY_AppUserModel_ToastActivatorCLSID` into `store`, releasing the temporary
/// `VT_CLSID` `PROPVARIANT` before returning.
fn set_toast_activator(store: &IPropertyStore, clsid: &str) -> windows::core::Result<()> {
    // SAFETY: `clsid` is converted to a NUL-terminated UTF-16 `HSTRING` for `CLSIDFromString`;
    // `InitPropVariantFromCLSID` allocates a `VT_CLSID` `PROPVARIANT` from the stack `GUID`
    // that `SetValue` copies and `PropVariantClear` frees immediately after.
    unsafe {
        let guid = CLSIDFromString(&HSTRING::from(clsid))?;
        let mut activator = InitPropVariantFromCLSID(std::ptr::from_ref(&guid))?;
        let set = store.SetValue(&PKEY_AppUserModel_ToastActivatorCLSID, &activator);
        _ = PropVariantClear(&mut activator);
        set
    }
}

/// Writes a shortcut at `path` that starts `target` in `workdir`, with its icon, `app_id` as
/// its AppUserModelID, optional `toast_clsid` as `PKEY_AppUserModel_ToastActivatorCLSID`, and
/// `description` as its tooltip.
pub fn create(
    path: &Path,
    target: &Path,
    app_id: &str,
    toast_clsid: Option<&str>,
    description: &str,
    workdir: &Path,
) -> Result<(), String> {
    com();
    let err = |what: &'static str| move |e: windows::core::Error| format!("shortcut {}: {what}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // SAFETY: COM calls on an object this function made, with strings that outlive each call;
    // every allocated PROPVARIANT is cleared via `PropVariantClear`.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        link.SetPath(&HSTRING::from(target.as_os_str())).map_err(err("target"))?;
        link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str())).map_err(err("working folder"))?;
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0).map_err(err("icon"))?;
        link.SetDescription(&HSTRING::from(description)).map_err(err("description"))?;
        let store: IPropertyStore = link.cast().map_err(err("properties"))?;
        // A string value in COM memory, as `InitPropVariantFromString` makes one: the store
        // copies it, and the copy here is cleared after.
        let id = SHStrDupW(&HSTRING::from(app_id)).map_err(err("app id"))?;
        let string = PROPVARIANT_0_0 { vt: VT_LPWSTR, Anonymous: PROPVARIANT_0_0_0 { pwszVal: id }, ..Default::default() };
        let mut value = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: std::mem::ManuallyDrop::new(string) } };
        let set = store.SetValue(&PKEY_AppUserModel_ID, &value);
        _ = PropVariantClear(&mut value);
        set.map_err(err("app id"))?;
        if let Some(clsid) = toast_clsid {
            set_toast_activator(&store, clsid).map_err(err("toast activator"))?;
        }
        store.Commit().map_err(err("app id"))?;
        let file: IPersistFile = link.cast().map_err(err("file"))?;
        file.Save(&HSTRING::from(path.as_os_str()), true).map_err(err("save"))?;
    }
    Ok(())
}

/// Stamps `PKEY_AppUserModel_ToastActivatorCLSID` in place on an existing shortcut without
/// overwriting its launch arguments, working directory, icon, or description.
pub fn stamp_toast_clsid(path: &Path, toast_clsid: &str) -> Result<(), String> {
    com();
    let err = |what: &'static str| move |e: windows::core::Error| format!("shortcut {}: {what}: {e}", path.display());
    // SAFETY: COM calls on an object this function made; `HSTRING` outlives `Load`,
    // `set_toast_activator` clears its temporary `PROPVARIANT`, and `Save(NULL, true)` writes
    // back to the loaded shortcut path in place.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        let file: IPersistFile = link.cast().map_err(err("file"))?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READWRITE).map_err(err("load"))?;
        let store: IPropertyStore = link.cast().map_err(err("properties"))?;
        set_toast_activator(&store, toast_clsid).map_err(err("toast activator"))?;
        store.Commit().map_err(err("toast activator"))?;
        file.Save(PCWSTR::null(), true).map_err(err("save"))?;
    }
    Ok(())
}

/// The program the shortcut at `path` starts.
pub fn target_of(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    com();
    // SAFETY: COM calls on an object this function made; the buffer outlives `GetPath`.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// The AppUserModelID (`PKEY_AppUserModel_ID`) stamped on the shortcut at `path`, if present.
pub fn app_id_of(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    com();
    // SAFETY: COM calls on an object this function made; the returned `PROPVARIANT` is always
    // released with `PropVariantClear` before returning.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
        let store: IPropertyStore = link.cast().ok()?;
        let mut value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let inner = &value.Anonymous.Anonymous;
        let id = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
            inner.Anonymous.pwszVal.to_string().ok()
        } else {
            None
        };
        _ = PropVariantClear(&mut value);
        id
    }
}
