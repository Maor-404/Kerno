use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

/// Supervises a dedicated per-VM `swtpm` TPM 2.0 emulator daemon over a Unix domain socket for Windows 11 Secure Boot + BitLocker.
pub struct SwtpmInstance {
    pub socket_path: PathBuf,
    pub state_dir: PathBuf,
    child: Child,
}

impl SwtpmInstance {
    pub fn spawn(swtpm_bin: &str, state_dir: &Path, socket_path: &Path) -> Result<Self, String> {
        fs::create_dir_all(state_dir).map_err(|e| format!("create swtpm dir: {e}"))?;
        let _ = fs::remove_file(socket_path);

        let ctrl_arg = format!("type=unixio,path={}", socket_path.display());
        let state_arg = format!("dir={}", state_dir.display());

        let child = Command::new(swtpm_bin)
            .args([
                "socket",
                "--tpm2",
                "--tpmstate",
                &state_arg,
                "--ctrl",
                &ctrl_arg,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn swtpm ({swtpm_bin}): {e}"))?;

        for _ in 0..30 {
            if socket_path.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        Ok(Self {
            socket_path: socket_path.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
            child,
        })
    }

    pub fn shutdown(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl Drop for SwtpmInstance {
    fn drop(&mut self) {
        self.shutdown();
    }
}
