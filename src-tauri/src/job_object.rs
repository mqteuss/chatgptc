#[cfg(windows)]
mod inner {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// Wraps a Windows Job Object configured with KILL_ON_JOB_CLOSE so every assigned
    /// child process tree terminates cleanly when this handle is dropped.
    pub struct WindowsJob {
        handle: HANDLE,
    }

    // SAFETY: Windows HANDLE for a Job Object can be shared/dropped safely across threads.
    unsafe impl Send for WindowsJob {}
    unsafe impl Sync for WindowsJob {}

    impl WindowsJob {
        pub fn new() -> anyhow::Result<Self> {
            unsafe {
                let handle = CreateJobObjectW(ptr::null(), ptr::null());
                if handle.is_null() {
                    let err = std::io::Error::last_os_error();
                    return Err(anyhow::anyhow!("CreateJobObjectW falhou: {err}"));
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast::<c_void>(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    CloseHandle(handle);
                    return Err(anyhow::anyhow!("SetInformationJobObject falhou: {err}"));
                }
                Ok(Self { handle })
            }
        }

        pub fn set_memory_limit(&self, max_bytes: usize) -> anyhow::Result<()> {
            unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
                info.JobMemoryLimit = max_bytes;
                let ok = SetInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast::<c_void>(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    let err = std::io::Error::last_os_error();
                    return Err(anyhow::anyhow!(
                        "SetInformationJobObject(JOB_MEMORY) falhou: {err}"
                    ));
                }
                Ok(())
            }
        }

        pub fn assign_handle(&self, proc_handle: HANDLE) -> anyhow::Result<()> {
            unsafe {
                let res = AssignProcessToJobObject(self.handle, proc_handle);
                if res == 0 {
                    let err = std::io::Error::last_os_error();
                    return Err(anyhow::anyhow!("AssignProcessToJobObject falhou: {err}"));
                }
                Ok(())
            }
        }

        pub fn assign_pid(&self, pid: u32) -> anyhow::Result<()> {
            unsafe {
                let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if proc_handle.is_null() {
                    let err = std::io::Error::last_os_error();
                    return Err(anyhow::anyhow!("OpenProcess falhou para PID {pid}: {err}"));
                }
                let res = AssignProcessToJobObject(self.handle, proc_handle);
                let err = if res == 0 {
                    Some(std::io::Error::last_os_error())
                } else {
                    None
                };
                CloseHandle(proc_handle);
                if let Some(err) = err {
                    return Err(anyhow::anyhow!(
                        "AssignProcessToJobObject falhou para PID {pid}: {err}"
                    ));
                }
                Ok(())
            }
        }
    }

    impl Drop for WindowsJob {
        fn drop(&mut self) {
            unsafe {
                if !self.handle.is_null() {
                    CloseHandle(self.handle);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod inner {
    pub struct WindowsJob;

    impl WindowsJob {
        pub fn new() -> anyhow::Result<Self> {
            Ok(Self)
        }

        pub fn assign_pid(&self, _pid: u32) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn set_memory_limit(&self, _max_bytes: usize) -> anyhow::Result<()> {
            Ok(())
        }
    }
}

pub use inner::WindowsJob;
