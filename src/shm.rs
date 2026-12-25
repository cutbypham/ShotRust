#[cfg(target_os = "windows")]
mod imp {
    use crate::CaptureResult;
    use image::RgbaImage;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery,
        FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    };

    const MAGIC: u32 = 0x5352_5354; // "SRST"
    const HEADER_SIZE: usize = std::mem::size_of::<ShmHeader>();

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ShmHeader {
        magic: u32,
        width: u32,
        height: u32,
        screen_count: u32,
        origin_x: i32,
        origin_y: i32,
        primary_scale: f32,
        _reserved: u32,
    }

    pub struct OwnedHandle(HANDLE);
    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    impl OwnedHandle {
        pub fn raw(&self) -> HANDLE {
            self.0
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn ack_event_name(shm_name: &str) -> String {
        format!("{shm_name}_ack")
    }

    pub fn create_ack_event(shm_name: &str) -> Result<OwnedHandle, String> {
        let wide = to_wide(&ack_event_name(shm_name));
        let h = unsafe { CreateEventW(ptr::null(), 1, 0, wide.as_ptr()) };
        if h.is_null() {
            return Err("CreateEventW failed".to_string());
        }
        Ok(OwnedHandle(h))
    }

    pub fn wait_ack_and_drop(mapping: OwnedHandle, event: OwnedHandle, timeout_ms: u32) {
        unsafe {
            WaitForSingleObject(event.raw(), timeout_ms);
        }
        drop(event);
        drop(mapping);
    }

    pub fn write_capture(name: &str, cap: &CaptureResult) -> Result<OwnedHandle, String> {
        let raw_pixels = cap.image.as_raw();
        let total_size = HEADER_SIZE + raw_pixels.len();
        let size_hi = (total_size as u64 >> 32) as u32;
        let size_lo = (total_size as u64 & 0xFFFF_FFFF) as u32;
        let wide = to_wide(name);

        let h_map = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                size_hi,
                size_lo,
                wide.as_ptr(),
            )
        };
        if h_map.is_null() {
            return Err("CreateFileMappingW failed".to_string());
        }

        let view = unsafe { MapViewOfFile(h_map, FILE_MAP_WRITE, 0, 0, total_size) };
        if view.Value.is_null() {
            unsafe {
                CloseHandle(h_map);
            }
            return Err("MapViewOfFile (write) failed".to_string());
        }

        let header = ShmHeader {
            magic: MAGIC,
            width: cap.image.width(),
            height: cap.image.height(),
            screen_count: cap.screen_count as u32,
            origin_x: cap.origin_x,
            origin_y: cap.origin_y,
            primary_scale: cap.primary_scale,
            _reserved: 0,
        };

        unsafe {
            let dst = view.Value as *mut u8;
            ptr::write_unaligned(dst as *mut ShmHeader, header);
            ptr::copy_nonoverlapping(raw_pixels.as_ptr(), dst.add(HEADER_SIZE), raw_pixels.len());
            UnmapViewOfFile(view);
        }

        Ok(OwnedHandle(h_map))
    }

    pub fn read_capture(name: &str) -> Result<CaptureResult, String> {
        let wide = to_wide(name);
        let h_map = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
        if h_map.is_null() {
            return Err(format!("OpenFileMappingW failed for {name}"));
        }
        let _map_guard = OwnedHandle(h_map);

        let view = unsafe { MapViewOfFile(h_map, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            return Err("MapViewOfFile (read) failed".to_string());
        }

        let result = unsafe {
            let src = view.Value as *const u8;
            let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            let queried = VirtualQuery(
                view.Value as *const _,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            );
            if queried == 0 || mbi.RegionSize < HEADER_SIZE {
                Err("Shared memory region is too small for header".to_string())
            } else {
                let header = ptr::read_unaligned(src as *const ShmHeader);
                if header.magic != MAGIC {
                    Err("Invalid shared memory magic".to_string())
                } else {
                    let expected_len = (header.width as usize)
                        .checked_mul(header.height as usize)
                        .and_then(|n| n.checked_mul(4))
                        .ok_or_else(|| "Image dimensions overflow".to_string());
                    match expected_len {
                        Ok(len) => {
                            let required = HEADER_SIZE.checked_add(len);
                            if required.map_or(true, |req| req > mbi.RegionSize) {
                                Err("Shared memory region is smaller than header dimensions"
                                    .to_string())
                            } else {
                                let mut buf = vec![0_u8; len];
                                ptr::copy_nonoverlapping(
                                    src.add(HEADER_SIZE),
                                    buf.as_mut_ptr(),
                                    len,
                                );
                                RgbaImage::from_raw(header.width, header.height, buf)
                                    .map(|image| CaptureResult {
                                        image,
                                        screen_count: header.screen_count as usize,
                                        origin_x: header.origin_x,
                                        origin_y: header.origin_y,
                                        primary_scale: header.primary_scale,
                                    })
                                    .ok_or_else(|| "Invalid RGBA buffer size".to_string())
                            }
                        }
                        Err(e) => Err(e),
                    }
                }
            }
        };

        unsafe {
            UnmapViewOfFile(view);
        }

        // Signal daemon that we copied the pixels so it can free the mapping immediately.
        let ack_wide = to_wide(&ack_event_name(name));
        let h_evt = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, ack_wide.as_ptr()) };
        if !h_evt.is_null() {
            unsafe {
                SetEvent(h_evt);
                CloseHandle(h_evt);
            }
        }

        result
    }
}

#[cfg(target_os = "windows")]
pub use imp::{create_ack_event, read_capture, wait_ack_and_drop, write_capture};
