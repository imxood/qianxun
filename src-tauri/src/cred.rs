//! 实例凭据静态加密（B3 任务 6）。
//!
//! 取舍：Cargo.toml 冻结（用户未提交改动），不能加
//! `Win32_Security_Cryptography` feature，也没有 keyring crate——
//! 这里直接对系统 `crypt32.dll` 做 raw-dylib FFI（Windows 必带，
//! 无需任何 Cargo feature/新依赖），调 DPAPI 当前用户作用域加解密。
//! 非 Windows 平台无可用后端：返回 None，调用方维持明文并提示（不阻断）。
//!
//! 密文格式：`dpapi:v1:<标准 base64 blob>`。附加熵绑定到千寻应用，
//! 同机其它进程即便拿到 blob 也不能直接解（仍需同用户 DPAPI 主密钥）。

use base64::Engine as _;

const PREFIX: &str = "dpapi:v1:";
/// 附加熵（optional entropy）：应用级绑定，非秘密。
const ENTROPY: &[u8] = b"qianxun.server.instanceToken.v1";
/// CRYPTPROTECT_UI_FORBIDDEN：禁止弹系统 UI（服务/无交互场景必须）。
const UI_FORBIDDEN: u32 = 0x01;

/// 加密明文 → `dpapi:v1:<base64>`。不可用（非 Windows / DPAPI 失败）返回 None。
pub fn encrypt(plaintext: &str) -> Option<String> {
    let blob = protect(plaintext.as_bytes())?;
    Some(format!(
        "{PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(blob)
    ))
}

/// 解密密文槽 → 明文。格式不符 / 解码失败 / DPAPI 失败（换机、换用户、
/// 主密钥损坏）返回 None——调用方保留密文槽并提示重新配置，不阻断启动。
pub fn decrypt(encoded: &str) -> Option<String> {
    let payload = encoded.strip_prefix(PREFIX)?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()?;
    let plain = unprotect(&blob)?;
    String::from_utf8(plain).ok()
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Option<Vec<u8>> {
    use dpapi::{DataBlob, crypt_protect_data};
    let input = DataBlob::from_bytes(data);
    let entropy = DataBlob::from_bytes(ENTROPY);
    let mut output = DataBlob::empty();
    // SAFETY: 输入 blob 指向存活切片；输出由 CryptProtectData 分配，
    // 成功后拷贝并 LocalFree；失败时输出未分配（置零初始化）。
    let ok = unsafe {
        crypt_protect_data(
            &input,
            std::ptr::null(),
            &entropy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(output.take())
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use dpapi::{DataBlob, crypt_unprotect_data};
    let input = DataBlob::from_bytes(data);
    let entropy = DataBlob::from_bytes(ENTROPY);
    let mut output = DataBlob::empty();
    // SAFETY: 同 protect；描述串指针传 null（不需要回读描述）。
    let ok = unsafe {
        crypt_unprotect_data(
            &input,
            std::ptr::null_mut(),
            &entropy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(output.take())
}

#[cfg(not(windows))]
fn protect(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
fn unprotect(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

/// DPAPI FFI：raw-dylib 直接动态链接系统 DLL，不需要导入库，
/// 也不依赖 windows-sys 的 feature 开关（Cargo.toml 冻结期的替代路线）。
#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    pub struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    impl DataBlob {
        /// 借用外部字节（只读输入；API 不会写入输入 blob）。
        pub fn from_bytes(bytes: &[u8]) -> Self {
            Self {
                cb_data: bytes.len() as u32,
                pb_data: bytes.as_ptr() as *mut u8,
            }
        }

        pub fn empty() -> Self {
            Self {
                cb_data: 0,
                pb_data: std::ptr::null_mut(),
            }
        }

        /// 拷贝 API 分配的内存并 LocalFree。调用前提：API 返回成功。
        pub fn take(&mut self) -> Vec<u8> {
            let bytes = if self.pb_data.is_null() || self.cb_data == 0 {
                Vec::new()
            } else {
                // SAFETY: API 成功时 pb_data 指向 cb_data 字节的可读内存。
                unsafe { std::slice::from_raw_parts(self.pb_data, self.cb_data as usize) }.to_vec()
            };
            if !self.pb_data.is_null() {
                // SAFETY: DPAPI 输出内存约定用 LocalFree 释放。
                unsafe { local_free(self.pb_data as *mut c_void) };
            }
            self.pb_data = std::ptr::null_mut();
            self.cb_data = 0;
            bytes
        }
    }

    #[link(name = "crypt32", kind = "raw-dylib")]
    extern "system" {
        pub fn CryptProtectData(
            data_in: *const DataBlob,
            description: *const u16,
            optional_entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;

        pub fn CryptUnprotectData(
            data_in: *const DataBlob,
            description: *mut *mut u16,
            optional_entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    /// SAFETY 契约见调用点：仅释放 DPAPI 输出指针。
    unsafe fn local_free(mem: *mut c_void) {
        let _ = LocalFree(mem);
    }

    pub use CryptProtectData as crypt_protect_data;
    pub use CryptUnprotectData as crypt_unprotect_data;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 非密文或损坏密文解密返回none() {
        assert!(decrypt("plaintext-token").is_none());
        assert!(decrypt("dpapi:v1:!!!not-base64!!!").is_none());
        // 合法 base64 但不是 DPAPI blob。
        assert!(decrypt("dpapi:v1:AAAA").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn dpapi加解密往返() {
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let enc = encrypt(token).expect("Windows DPAPI 应可用");
        assert!(enc.starts_with("dpapi:v1:"));
        assert!(!enc.contains(token), "密文不得含明文");
        assert_eq!(decrypt(&enc).as_deref(), Some(token));
    }

    #[cfg(windows)]
    #[test]
    fn dpapi篡改密文解密失败() {
        let enc = encrypt("secret").expect("加密成功");
        // 翻转 payload 中段一个 base64 字符 → blob 字节必变（避开末尾
        // padding 位等价区）→ DPAPI 完整性校验失败。
        let mut chars: Vec<char> = enc.chars().collect();
        let mid = PREFIX.len() + 4;
        chars[mid] = if chars[mid] == 'A' { 'B' } else { 'A' };
        let tampered: String = chars.into_iter().collect();
        assert!(decrypt(&tampered).is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn 非windows维持不可用() {
        assert!(encrypt("secret").is_none());
    }
}
