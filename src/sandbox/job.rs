#[cfg(not(target_os = "windows"))]
compile_error!("src/sandbox/job.rs requiere Windows (Win32 Job Objects).");

use std::mem::size_of;

use anyhow::{Context, Result};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation, OpenJobObjectW,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};

const JOB_OBJECT_QUERY_ACCESS: u32 = 0x0004;
const JOB_OBJECT_TERMINATE_ACCESS: u32 = 0x0008;

/// Estadísticas en tiempo real de un Job Object activo.
#[derive(Debug, Clone, Copy)]
pub struct JobStats {
    pub active_processes: u32,
    pub peak_memory_bytes: usize,
}

/// Wrapper seguro (RAII) para Windows Job Objects (`Rooster_Job_<id>`).
pub struct RoosterJob {
    name: String,
    handle: HANDLE,
}

impl RoosterJob {
    /// Crea un Job Object nombrado (`Rooster_Job_<id>`) usando `CreateJobObjectW`.
    pub fn new(container_id: &str) -> Result<Self> {
        let name = format!("Rooster_Job_{}", container_id);
        let name_w = HSTRING::from(&name);

        let handle = unsafe { CreateJobObjectW(None, PCWSTR(name_w.as_ptr())) }
            .with_context(|| format!("CreateJobObjectW falló para '{}'", name))?;

        if handle.is_invalid() {
            anyhow::bail!("CreateJobObjectW devolvió un handle inválido para '{}'", name);
        }

        Ok(Self { name, handle })
    }

    /// Abre un Job Object existente (`Rooster_Job_<id>`) mediante `OpenJobObjectW`.
    pub fn open(container_id: &str) -> Result<Self> {
        let name = format!("Rooster_Job_{}", container_id);
        let name_w = HSTRING::from(&name);

        let handle = unsafe {
            OpenJobObjectW(
                JOB_OBJECT_QUERY_ACCESS | JOB_OBJECT_TERMINATE_ACCESS,
                false,
                PCWSTR(name_w.as_ptr()),
            )
        }
        .with_context(|| format!("OpenJobObjectW falló para '{}'", name))?;

        if handle.is_invalid() {
            anyhow::bail!("OpenJobObjectW devolvió un handle inválido para '{}'", name);
        }

        Ok(Self { name, handle })
    }

    /// Consulta estadísticas en tiempo real (`JobObjectBasicAccountingInformation` y memoria pico).
    pub fn query_stats(&self) -> Result<JobStats> {
        let mut acct = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                self.handle,
                JobObjectBasicAccountingInformation,
                (&mut acct as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        }
        .context("QueryInformationJobObject (BasicAccountingInformation) falló")?;

        let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let peak_memory_bytes = unsafe {
            QueryInformationJobObject(
                self.handle,
                JobObjectExtendedLimitInformation,
                (&mut ext as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
        }
        .map(|_| ext.PeakJobMemoryUsed)
        .unwrap_or(0);

        Ok(JobStats {
            active_processes: acct.ActiveProcesses,
            peak_memory_bytes,
        })
    }

    /// Termina instantáneamente todos los procesos del Job Object mediante `TerminateJobObject`.
    pub fn terminate(&self, exit_code: u32) -> Result<()> {
        unsafe { TerminateJobObject(self.handle, exit_code) }
            .with_context(|| format!("TerminateJobObject falló para '{}'", self.name))?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Configura límites estrictos con `SetInformationJobObject`:
    /// - `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
    /// - `JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY` si se indica `mem_bytes`
    /// - `JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP` con `CpuRate = pct * 100`
    pub fn set_limits(&self, mem_bytes: Option<usize>, cpu_percent: Option<u32>) -> Result<()> {
        let mut ext_limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        if let Some(bytes) = mem_bytes {
            flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY;
            ext_limits.ProcessMemoryLimit = bytes;
            ext_limits.JobMemoryLimit = bytes;
        }

        ext_limits.BasicLimitInformation.LimitFlags = flags;

        unsafe {
            SetInformationJobObject(
                self.handle,
                JobObjectExtendedLimitInformation,
                (&ext_limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .context("SetInformationJobObject (JobObjectExtendedLimitInformation) falló")?;

        if let Some(pct) = cpu_percent {
            let clamped = pct.clamp(1, 100);
            let cpu_info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                    | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                    CpuRate: clamped * 100,
                },
            };

            unsafe {
                SetInformationJobObject(
                    self.handle,
                    JobObjectCpuRateControlInformation,
                    (&cpu_info as *const JOBOBJECT_CPU_RATE_CONTROL_INFORMATION).cast(),
                    size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                )
            }
            .context("SetInformationJobObject (JobObjectCpuRateControlInformation) falló")?;
        }

        Ok(())
    }

    /// Asigna un proceso al Job Object mediante `AssignProcessToJobObject`.
    pub fn assign_process(&self, process_handle: HANDLE) -> Result<()> {
        unsafe { AssignProcessToJobObject(self.handle, process_handle) }.with_context(|| {
            format!(
                "AssignProcessToJobObject falló al vincular proceso a '{}'",
                self.name
            )
        })?;
        Ok(())
    }
}

impl Drop for RoosterJob {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}
