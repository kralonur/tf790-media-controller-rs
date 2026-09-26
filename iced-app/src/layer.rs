use std::{
    ffi::c_void,
    io::{Error as IoError, Result as IoResult},
};

use libloading::{Library, Symbol};

// This is the device image's dynamically linked Allwinner display library.
const DISPLAY_LIBRARY: &str = "/usr/lib/eyesee-mpp/libhwdisplay.so";
// `layer_get_para` uses a 184-byte parameter block in the TF790 vendor ABI.
const PARAMETER_BYTES: usize = 184;
// Byte offsets in the vendor layer-parameter block.
const ADDRESS_OFFSET: usize = 0x20;
const ENABLE_OFFSET: usize = 0xa8;
const CHANNEL_OFFSET: usize = 0xac;
const LAYER_OFFSET: usize = 0xb0;
// The TF790 panel is display-engine channel 2, layer 0.
const PANEL_CHANNEL: i32 = 2;
const PANEL_LAYER: i32 = 0;
// Framebuffer zero is the display engine's low address window.
const FRAMEBUFFER_ADDRESS: u32 = 0;
const LAYER_ENABLED: u32 = 1;

type DisplayInit = unsafe extern "C" fn() -> libc::c_int;
type LayerParameterFunction = unsafe extern "C" fn(*mut c_void) -> libc::c_int;

pub struct DisplayLayer {
    // Retain the library while its function pointers are in use.
    _library: Library,
    set_parameters: LayerParameterFunction,
    original_parameters: [u8; PARAMETER_BYTES],
}

impl DisplayLayer {
    pub fn activate() -> IoResult<Self> {
        // SAFETY: the absolute path names the TF790 vendor library, and the ARM release
        // executable is dynamically linked so musl's loader can load it and its dependencies.
        let library = unsafe { Library::new(DISPLAY_LIBRARY) }
            .map_err(|error| IoError::other(format!("load {DISPLAY_LIBRARY}: {error}")))?;

        if let Ok(initialize) = unsafe { library.get::<DisplayInit>(b"hw_display_init\0") } {
            // SAFETY: this optional symbol has the vendor library's C ABI initializer signature.
            unsafe { initialize() };
        }

        // SAFETY: these symbols are the vendor API functions with the documented C ABI.
        let get_parameters: Symbol<'_, LayerParameterFunction> = unsafe {
            library
                .get(b"layer_get_para\0")
                .map_err(|error| IoError::other(format!("load layer_get_para: {error}")))?
        };
        // SAFETY: this symbol is the vendor API function with the documented C ABI.
        let set_parameters: Symbol<'_, LayerParameterFunction> = unsafe {
            library
                .get(b"layer_set_para\0")
                .map_err(|error| IoError::other(format!("load layer_set_para: {error}")))?
        };
        let get_parameters = *get_parameters;
        let set_parameters = *set_parameters;

        let mut original_parameters = [0; PARAMETER_BYTES];
        write_i32(&mut original_parameters, CHANNEL_OFFSET, PANEL_CHANNEL);
        write_i32(&mut original_parameters, LAYER_OFFSET, PANEL_LAYER);
        // SAFETY: the buffer has the vendor ABI's required size and initialized selectors.
        let status = unsafe { get_parameters(original_parameters.as_mut_ptr().cast()) };
        if status != 0 {
            return Err(IoError::other(format!(
                "layer_get_para failed with status {status}"
            )));
        }

        let mut active_parameters = original_parameters;
        write_u32(&mut active_parameters, ADDRESS_OFFSET, FRAMEBUFFER_ADDRESS);
        write_u32(&mut active_parameters, ENABLE_OFFSET, LAYER_ENABLED);
        // SAFETY: the parameter block was returned by `layer_get_para` and retains its ABI size.
        let status = unsafe { set_parameters(active_parameters.as_mut_ptr().cast()) };
        if status != 0 {
            // SAFETY: the original block is unchanged and still contains the current layer data.
            let _ = unsafe { set_parameters(original_parameters.as_mut_ptr().cast()) };
            return Err(IoError::other(format!(
                "layer_set_para failed with status {status}"
            )));
        }

        Ok(Self {
            _library: library,
            set_parameters,
            original_parameters,
        })
    }
}

impl Drop for DisplayLayer {
    fn drop(&mut self) {
        // Best effort: Drop cannot report a display-driver failure during shutdown.
        // SAFETY: `original_parameters` is the complete block read from the vendor API, and the
        // function pointer remains valid because `_library` is still loaded.
        let _ = unsafe { (self.set_parameters)(self.original_parameters.as_mut_ptr().cast()) };
    }
}

fn write_i32(parameters: &mut [u8; PARAMETER_BYTES], offset: usize, value: i32) {
    parameters[offset..offset + size_of::<i32>()].copy_from_slice(&value.to_ne_bytes());
}

fn write_u32(parameters: &mut [u8; PARAMETER_BYTES], offset: usize, value: u32) {
    parameters[offset..offset + size_of::<u32>()].copy_from_slice(&value.to_ne_bytes());
}
