#[cfg(not(target_os = "windows"))]
compile_error!("src/sandbox/isolation.rs requiere Windows (AppContainer / ACL Win32).");

use std::path::Path;
use std::ptr::null_mut;

use anyhow::{Context, Result};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, GENERIC_ALL, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
    GRANT_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows::Win32::Security::{
    ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, FreeSid, OBJECT_INHERIT_ACE,
    PSECURITY_DESCRIPTOR, PSID,
};

/// Wrapper seguro para perfiles AppContainer (`Rooster.Container.<id>`) y asignación de ACLs.
pub struct RoosterContainerProfile {
    name: String,
    sid: PSID,
}

impl RoosterContainerProfile {
    /// Crea o carga un perfil AppContainer único por contenedor (`Rooster.Container.<id>`)
    /// usando `CreateAppContainerProfile` (con fallback a `DeriveAppContainerSidFromAppContainerName`).
    pub fn create_or_open(container_id: &str) -> Result<Self> {
        let name = format!("Rooster.Container.{}", container_id);
        let display_name = format!("Rooster Container {}", container_id);
        let description = "Perfil AppContainer aislado para contenedor Rooster";

        let name_w = HSTRING::from(&name);
        let display_w = HSTRING::from(&display_name);
        let desc_w = HSTRING::from(description);

        let sid = match unsafe {
            CreateAppContainerProfile(
                PCWSTR(name_w.as_ptr()),
                PCWSTR(display_w.as_ptr()),
                PCWSTR(desc_w.as_ptr()),
                None,
            )
        } {
            Ok(sid) => sid,
            Err(_) => unsafe { DeriveAppContainerSidFromAppContainerName(PCWSTR(name_w.as_ptr())) }
                .with_context(|| {
                    format!(
                        "No se pudo crear ni derivar el perfil AppContainer '{}'",
                        name
                    )
                })?,
        };

        Ok(Self { name, sid })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn sid(&self) -> PSID {
        self.sid
    }

    /// Otorga permisos explícitos de lectura/escritura/ejecución (`GENERIC_ALL` con herencia
    /// `CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE`) sobre `%LOCALAPPDATA%\Rooster\containers\<id>\rootfs`
    /// al SID del AppContainer usando `SetEntriesInAclW` y `SetNamedSecurityInfoW`.
    pub fn grant_rootfs_access(&self, rootfs_path: &Path) -> Result<()> {
        let path_w = HSTRING::from(rootfs_path.to_string_lossy().as_ref());

        let mut old_dacl: *mut ACL = null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();

        let get_res = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(path_w.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut old_dacl),
                None,
                &mut sd,
            )
        };
        if get_res != ERROR_SUCCESS {
            anyhow::bail!(
                "GetNamedSecurityInfoW falló sobre {:?}: {:?}",
                rootfs_path,
                get_res
            );
        }

        let ea = EXPLICIT_ACCESS_W {
            grfAccessPermissions: GENERIC_ALL.0,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: Default::default(),
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: PWSTR(self.sid.0 as *mut u16),
            },
        };

        let mut new_dacl: *mut ACL = null_mut();
        let acl_res = unsafe { SetEntriesInAclW(Some(&[ea]), Some(old_dacl), &mut new_dacl) };
        if acl_res != ERROR_SUCCESS {
            if !sd.0.is_null() {
                unsafe {
                    let _ = LocalFree(HLOCAL(sd.0));
                }
            }
            anyhow::bail!("SetEntriesInAclW falló sobre {:?}: {:?}", rootfs_path, acl_res);
        }

        let set_res = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR(path_w.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                PSID::default(),
                PSID::default(),
                Some(new_dacl),
                None,
            )
        };

        if !new_dacl.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(new_dacl.cast()));
            }
        }
        if !sd.0.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(sd.0));
            }
        }

        if set_res != ERROR_SUCCESS {
            anyhow::bail!(
                "SetNamedSecurityInfoW falló sobre {:?}: {:?}",
                rootfs_path,
                set_res
            );
        }

        Ok(())
    }

    /// Revoca el perfil AppContainer usando `DeleteAppContainerProfile`.
    pub fn cleanup(profile_name: &str) -> Result<()> {
        let _ = std::process::Command::new("CheckNetIsolation.exe")
            .args(["LoopbackExempt", "-d", &format!("-n={}", profile_name)])
            .output();

        let name_w = HSTRING::from(profile_name);
        unsafe { DeleteAppContainerProfile(PCWSTR(name_w.as_ptr())) }.with_context(|| {
            format!(
                "DeleteAppContainerProfile falló para '{}'",
                profile_name
            )
        })?;
        Ok(())
    }
}

impl Drop for RoosterContainerProfile {
    fn drop(&mut self) {
        if !self.sid.0.is_null() {
            unsafe {
                FreeSid(self.sid);
            }
        }
    }
}
