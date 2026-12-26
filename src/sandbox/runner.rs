#[cfg(not(target_os = "windows"))]
compile_error!("src/sandbox/runner.rs requiere Windows (Win32 CreateProcessW + AppContainer).");

use std::collections::BTreeMap;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use anyhow::{Context, Result};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    CreateWellKnownSid, WinCapabilityInternetClientServerSid, WinCapabilityInternetClientSid,
    WinCapabilityPrivateNetworkClientServerSid, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
};
use windows::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

const SE_GROUP_ENABLED: u32 = 0x0000_0004;
const SECURITY_MAX_SID_BYTES: usize = 68;

/// Configuración de lanzamiento para un proceso aislado en Rooster.
pub struct RunnerConfig<'a> {
    pub command_line: &'a str,
    pub rootfs: &'a Path,
    pub workdir: Option<&'a str>,
    pub env_vars: &'a BTreeMap<String, String>,
    pub allow_network: bool,
}

/// Proceso hijo ejecutándose dentro de un `RoosterContainerProfile` y `RoosterJob`.
pub struct SandboxedProcess {
    pid: u32,
    process_handle: HANDLE,
    thread_handle: HANDLE,
}

impl SandboxedProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Espera a que el proceso finalice y devuelve su código de salida.
    pub fn wait(&self) -> Result<u32> {
        unsafe {
            WaitForSingleObject(self.process_handle, INFINITE);
        }
        let mut exit_code: u32 = 0;
        unsafe { GetExitCodeProcess(self.process_handle, &mut exit_code) }
            .context("GetExitCodeProcess falló")?;
        Ok(exit_code)
    }
}

impl Drop for SandboxedProcess {
    fn drop(&mut self) {
        unsafe {
            if !self.thread_handle.is_invalid() {
                let _ = CloseHandle(self.thread_handle);
            }
            if !self.process_handle.is_invalid() {
                let _ = CloseHandle(self.process_handle);
            }
        }
    }
}

/// Lanza un proceso aislado en `RoosterContainerProfile`:
/// 1. Configura `STARTUPINFOEXW` con `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`
///    (incluyendo `WinCapabilityInternetClientSid` solo si `allow_network == true`).
/// 2. Redirige `stdin`, `stdout` y `stderr` de la consola actual (`STARTF_USESTDHANDLES`).
/// 3. Crea el proceso suspendido (`CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT`)
///    con `lpCurrentDirectory` y variables `PATH`, `TEMP`, `TMP`, `USERPROFILE` dentro de `rootfs`.
/// 4. Asigna el proceso al `RoosterJob` antes de llamar a `ResumeThread`.
pub fn launch_container_process(
    profile: &super::isolation::RoosterContainerProfile,
    job: &super::job::RoosterJob,
    config: &RunnerConfig<'_>,
) -> Result<SandboxedProcess> {
    let mut cap_buffers: Vec<Vec<u8>> = Vec::new();
    let mut capabilities: Vec<SID_AND_ATTRIBUTES> = Vec::new();

    if config.allow_network {
        for sid_type in [
            WinCapabilityInternetClientSid,
            WinCapabilityInternetClientServerSid,
            WinCapabilityPrivateNetworkClientServerSid,
        ] {
            let mut buf = vec![0u8; SECURITY_MAX_SID_BYTES];
            let mut sid_size = buf.len() as u32;
            let cap_psid = PSID(buf.as_mut_ptr().cast());
            unsafe { CreateWellKnownSid(sid_type, None, cap_psid, &mut sid_size) }
                .with_context(|| format!("CreateWellKnownSid ({:?}) falló", sid_type))?;
            cap_buffers.push(buf);
        }

        for buf in &mut cap_buffers {
            capabilities.push(SID_AND_ATTRIBUTES {
                Sid: PSID(buf.as_mut_ptr().cast()),
                Attributes: SE_GROUP_ENABLED,
            });
        }

        // Habilita exención de loopback (127.0.0.1) en modo best-effort para servidores locales.
        let _ = std::process::Command::new("CheckNetIsolation.exe")
            .args(["LoopbackExempt", "-a", &format!("-n={}", profile.name())])
            .output();
    }

    let mut attr_size: usize = 0;
    let _ = unsafe {
        InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), 1, 0, &mut attr_size)
    };

    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr().cast());

    unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) }
        .context("InitializeProcThreadAttributeList falló")?;

    let mut sec_caps = SECURITY_CAPABILITIES {
        AppContainerSid: profile.sid(),
        Capabilities: if capabilities.is_empty() {
            null_mut()
        } else {
            capabilities.as_mut_ptr()
        },
        CapabilityCount: capabilities.len() as u32,
        Reserved: 0,
    };

    if let Err(err) = unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            Some((&mut sec_caps as *mut SECURITY_CAPABILITIES).cast()),
            size_of::<SECURITY_CAPABILITIES>(),
            None,
            None,
        )
    } {
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        return Err(err).context("UpdateProcThreadAttribute (SECURITY_CAPABILITIES) falló");
    }

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = unsafe { GetStdHandle(STD_INPUT_HANDLE) }.unwrap_or_default();
    si.StartupInfo.hStdOutput = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.unwrap_or_default();
    si.StartupInfo.hStdError = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.unwrap_or_default();
    si.lpAttributeList = attr_list;

    let working_dir: PathBuf = match config.workdir {
        Some(wd) if !wd.trim().is_empty() => {
            let trimmed = wd.trim().trim_start_matches(['/', '\\']);
            let target = config.rootfs.join(trimmed);
            let _ = fs::create_dir_all(&target);
            target
        }
        _ => config.rootfs.to_path_buf(),
    };

    let resolved_cmd = resolve_executable_in_rootfs(config.rootfs, config.command_line);
    let env_block = build_container_env_block(config.rootfs, config.env_vars)?;
    let mut cmd_utf16: Vec<u16> = resolved_cmd.encode_utf16().chain(Some(0)).collect();
    let cwd_w = HSTRING::from(working_dir.to_string_lossy().as_ref());
    let mut pi = PROCESS_INFORMATION::default();

    let create_res = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_utf16.as_mut_ptr()),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            Some(env_block.as_ptr().cast()),
            PCWSTR(cwd_w.as_ptr()),
            &si.StartupInfo,
            &mut pi,
        )
    };

    unsafe { DeleteProcThreadAttributeList(attr_list) };

    create_res.with_context(|| {
        format!(
            "CreateProcessW falló al iniciar '{}' dentro de AppContainer",
            config.command_line
        )
    })?;

    let proc = SandboxedProcess {
        pid: pi.dwProcessId,
        process_handle: pi.hProcess,
        thread_handle: pi.hThread,
    };

    // Asignamos el proceso al Job Object ANTES de reanudar el hilo principal.
    job.assign_process(proc.process_handle)?;

    unsafe {
        ResumeThread(proc.thread_handle);
    }

    Ok(proc)
}

/// Si el ejecutable (ej. `python.exe` o `busybox.exe`) existe en `rootfs` o `rootfs\bin`,
/// resuelve su ruta completa para que `CreateProcessW` lo encuentre aunque `WORKDIR` sea distinto.
fn resolve_executable_in_rootfs(rootfs: &Path, command_line: &str) -> String {
    let trimmed = command_line.trim_start();
    if trimmed.starts_with('"') {
        return command_line.to_string();
    }
    let (exe, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    if exe.contains(['\\', '/']) {
        return command_line.to_string();
    }
    for candidate in [rootfs.join(exe), rootfs.join("bin").join(exe)] {
        if candidate.is_file() {
            return format!("\"{}\"{}", candidate.to_string_lossy(), rest);
        }
    }
    command_line.to_string()
}

/// Construye un bloque de entorno UTF-16 (`KEY=VALUE\0...\0\0`) aislado dentro de `rootfs`,
/// heredando variables base del sistema, sobrescribiendo rutas de usuario hacia `rootfs`,
/// inyectando `extra_env` (`ENV` de `image.json`) y ordenando por clave sin distinguir mayúsculas.
fn build_container_env_block(
    rootfs: &Path,
    extra_env: &BTreeMap<String, String>,
) -> Result<Vec<u16>> {
    let tmp_dir = rootfs.join("tmp");
    let _ = fs::create_dir_all(&tmp_dir);

    let rootfs_str = rootfs.to_string_lossy().into_owned();
    let tmp_str = tmp_dir.to_string_lossy().into_owned();
    let bin_dir = rootfs.join("bin");

    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let mut path_val = format!(
        "{};{};{}\\System32;{}",
        rootfs_str,
        bin_dir.to_string_lossy(),
        system_root,
        system_root
    );

    // Usamos clave en mayúsculas para garantizar orden alfabético case-insensitive requerido por Windows.
    let mut env_map: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (k, v) in std::env::vars() {
        if k.is_empty() || k.starts_with('=') {
            continue;
        }
        env_map.insert(k.to_ascii_uppercase(), (k, v));
    }

    env_map.insert("TEMP".to_string(), ("TEMP".to_string(), tmp_str.clone()));
    env_map.insert("TMP".to_string(), ("TMP".to_string(), tmp_str));
    env_map.insert(
        "USERPROFILE".to_string(),
        ("USERPROFILE".to_string(), rootfs_str.clone()),
    );
    env_map.insert("HOME".to_string(), ("HOME".to_string(), rootfs_str));

    for (k, v) in extra_env {
        if k.eq_ignore_ascii_case("PATH") {
            path_val = format!("{};{}", v, path_val);
        } else {
            env_map.insert(k.to_ascii_uppercase(), (k.clone(), v.clone()));
        }
    }
    env_map.insert("PATH".to_string(), ("PATH".to_string(), path_val));

    let mut block = Vec::new();
    for (_, (k, v)) in env_map {
        let entry = format!("{}={}", k, v);
        block.extend(entry.encode_utf16());
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

