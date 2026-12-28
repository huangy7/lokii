use std::ffi::c_void;
use std::ptr::NonNull;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// 持有非空 CoreFoundation 对象引用并在析构时自动 `CFRelease` 的零开销 RAII 守卫。
pub(crate) struct OwnedCfRef(NonNull<c_void>);

impl OwnedCfRef {
    /// 接管调用方已拥有引用计数的 CF 指针；空指针返回 `None`，在类型层杜绝 `CFRelease(NULL)`。
    #[inline]
    pub(crate) unsafe fn from_owned(ptr: *mut c_void) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for OwnedCfRef {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_owned_null_returns_none_without_release() {
        let guard = unsafe { OwnedCfRef::from_owned(std::ptr::null_mut()) };
        assert!(guard.is_none());
    }
}
