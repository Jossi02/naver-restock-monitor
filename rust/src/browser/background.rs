//! A headed Chrome on a per-session, non-input Win32 desktop.
use anyhow::{Context, Result, ensure};
use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    ptr::{null, null_mut},
    time::Duration,
};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WAIT_TIMEOUT},
    System::{JobObjects::*, StationsAndDesktops::*, Threading::*},
    UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    },
};

// HDESK is process-wide, not a CloseHandle-compatible kernel handle.
struct Desktop(HDESK);

impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            CloseDesktop(self.0);
        }
    }
}

impl Desktop {
    fn create(name: &[u16]) -> Result<Self> {
        let access =
            DESKTOP_CREATEWINDOW | DESKTOP_ENUMERATE | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS;
        // CreateDesktopW can assign the desktop to its calling thread. Keep that
        // thread short-lived and never give the handle DESKTOP_SWITCHDESKTOP.
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let h = unsafe {
                        CreateDesktopW(name.as_ptr(), null(), null_mut(), 0, access, null())
                    };
                    if h == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Self(h))
                })?
                .join()
                .map_err(|_| anyhow::anyhow!("데스크톱 생성 스레드 오류"))?
                .context("별도 Windows 데스크톱을 만들 수 없어 조회를 중단했습니다.")
        })
    }

    fn window(&self, pid: u32) -> Option<HWND> {
        struct Search {
            pid: u32,
            found: Option<HWND>,
        }
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
            // EnumDesktopWindows calls us synchronously while Search is alive.
            let search = unsafe { &mut *(data as *mut Search) };
            let mut owner = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
            }
            if owner == search.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut class = [0u16; 128];
                let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
                if String::from_utf16_lossy(&class[..n as usize]).starts_with("Chrome_WidgetWin_") {
                    search.found = Some(hwnd);
                    return 0;
                }
            }
            1
        }
        let mut search = Search { pid, found: None };
        unsafe {
            EnumDesktopWindows(self.0, Some(visit), &mut search as *mut Search as LPARAM);
        }
        search.found
    }
}

fn executable(configured: Option<&str>) -> Result<PathBuf> {
    let path = if let Some(path) = configured {
        std::path::absolute(path)?
    } else {
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|dir| PathBuf::from(dir).join("Google/Chrome/Application/chrome.exe"))
            .find(|p| p.is_file())
            .context("Chrome을 찾지 못했습니다. CHROME_BINARY를 지정하세요.")?
    };
    ensure!(path.is_file(), "CHROME_BINARY 경로를 확인하세요.");
    Ok(path)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn kill_on_close_job() -> io::Result<OwnedHandle> {
    // Unnamed, non-inheritable job. Closing our only handle also covers GUI exit.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job == 0 {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job as _);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job.as_raw_handle() as isize,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

// Attach before the new-session command, so driver-launched Chrome children
// cannot outlive a crashed or unresponsive driver on Windows.
pub(super) fn driver_job(child: &tokio::process::Child) -> Result<OwnedHandle> {
    let job = kill_on_close_job()?;
    let process = child
        .raw_handle()
        .context("ChromeDriver가 조기 종료됐습니다.")?;
    if unsafe { AssignProcessToJobObject(job.as_raw_handle() as isize, process as isize) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(job)
}

pub(super) struct Chrome {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
    desktop: Desktop,
    pub(super) profile: TempDir,
}

impl Chrome {
    fn spawn(path: PathBuf) -> Result<Self> {
        let profile = tempfile::Builder::new()
            .prefix("restock-chrome-")
            .tempdir()?;
        let binary = path.to_str().context("Chrome 경로 오류")?;
        let dir = profile.path().to_str().context("임시 폴더 경로 오류")?;
        ensure!(
            !binary.contains(['"', '\0']) && !dir.contains(['"', '\0']),
            "잘못된 Chrome 경로"
        );
        let mut command = wide(&format!(
            "\"{binary}\" \"--user-data-dir={dir}\" {} --remote-debugging-port=0 --enable-automation \
             --no-default-browser-check --no-service-autorun --disable-sync --test-type=webdriver data:,",
            super::CHROME_ARGS.join(" ")
        ));
        let mut name = wide(&format!("RestockChrome-{:032x}", fastrand::u128(..)));
        let desktop = Desktop::create(&name)?;
        let job = kill_on_close_job()?;
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: name.as_mut_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // Explicit executable, mutable UTF-16 command, no shell or inherited handles.
        // Do not let Chrome start any children before it belongs to this job.
        let process = unsafe {
            if CreateProcessW(
                wide(binary).as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_NO_WINDOW | CREATE_SUSPENDED,
                null(),
                null(),
                &startup,
                &mut info,
            ) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            let process = OwnedHandle::from_raw_handle(info.hProcess as _);
            let thread = OwnedHandle::from_raw_handle(info.hThread as _);
            if AssignProcessToJobObject(
                job.as_raw_handle() as isize,
                process.as_raw_handle() as isize,
            ) == 0
                || ResumeThread(thread.as_raw_handle() as isize) == u32::MAX
            {
                let error = io::Error::last_os_error();
                TerminateProcess(process.as_raw_handle() as isize, 1);
                return Err(error.into());
            }
            process
        };
        Ok(Self {
            job,
            process,
            pid: info.dwProcessId,
            desktop,
            profile,
        })
    }

    fn running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.as_raw_handle() as isize, 0) == WAIT_TIMEOUT }
    }

    pub(super) async fn start(configured: Option<&str>) -> Result<(Self, String)> {
        let path = executable(configured)?;
        let chrome = tokio::task::spawn_blocking(move || Self::spawn(path))
            .await?
            .context("일반 Chrome을 별도 데스크톱에서 실행할 수 없습니다.")?;
        let file = chrome.profile.path().join("DevToolsActivePort");
        let port = timeout(Duration::from_secs(15), async {
            loop {
                ensure!(chrome.running(), "백그라운드 Chrome이 조기 종료됐습니다.");
                if let Ok(contents) = std::fs::read_to_string(&file)
                    && let Some(Ok(port @ 1..)) = contents.lines().next().map(str::parse::<u16>)
                    && chrome.desktop.window(chrome.pid).is_some()
                {
                    return Ok::<_, anyhow::Error>(port);
                }
                sleep(Duration::from_millis(75)).await;
            }
        })
        .await
        .context("분리된 Chrome 창을 확인하지 못해 조회를 중단했습니다.")??;
        Ok((chrome, format!("127.0.0.1:{port}")))
    }

    pub(super) async fn close(self) {
        if self.running()
            && let Some(hwnd) = self.desktop.window(self.pid)
        {
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        for _ in 0..40 {
            if !self.running() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        // Cancellation and failed driver attachment also release the profile.
        if self.running() {
            unsafe {
                TerminateJobObject(self.job.as_raw_handle() as isize, 1);
                WaitForSingleObject(self.process.as_raw_handle() as isize, 1500);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_binary_never_uses_default_chrome() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("missing.exe");
        assert!(Chrome::start(path.to_str()).await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires installed Chrome, opens only a blank page on a private desktop"]
    async fn background_cancel() -> Result<()> {
        let path = std::env::var("CHROME_BINARY").ok();
        let (chrome, _) = Chrome::start(path.as_deref()).await?;
        let process = chrome.process.try_clone()?;
        let profile = chrome.profile.path().to_owned();
        assert!(chrome.desktop.window(chrome.pid).is_some());
        drop(chrome);
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle() as isize, 1500) },
            0
        );
        assert!(
            !profile.exists(),
            "temporary profile left behind on cancellation"
        );
        Ok(())
    }
}
