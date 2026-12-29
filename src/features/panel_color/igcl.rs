//! Intel Graphics Control Library (igcl_api.h v1, Windows x64).
//! Version-zero structures; unused output fields are opaque, not interpreted.
use crate::native::win32::{self, BuiltInDisplay};
use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows::{
    core::{s, w},
    Win32::{
        Foundation::{FreeLibrary, HMODULE, LUID},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

type Handle = *mut c_void;
type Init = unsafe extern "C" fn(*mut u32, *mut Handle) -> u32;
type Close = unsafe extern "C" fn(Handle) -> u32;
type Enumerate = unsafe extern "C" fn(Handle, *mut u32, *mut Handle) -> u32;
type Call<T> = unsafe extern "C" fn(Handle, *mut T) -> u32;
const LUT: u32 = 2;
const CAPABILITY: u32 = 0;
const CURRENT: u32 = 1;

#[repr(C, align(8))]
struct Adapter {
    size: u32,
    version: u32,
    luid: *mut LUID,
    id_size: u32,
    rest: [u8; 300],
}
#[repr(C, align(8))]
struct Display {
    size: u32,
    version: u32,
    target: u32,
    other: [u8; 36],
    flags: u32,
    rest: [u8; 148],
}
#[repr(C, align(8))]
struct Block {
    size: u32,
    version: u32,
    id: u32,
    kind: u32,
    // ctl_pixtx_config_t is a union. Only inspect its 3D LUT variant.
    config_size: u32,
    config_version: u32,
    edge: u32,
    samples: *mut [f64; 3],
    rest: [u8; 104],
}
#[repr(C, align(8))]
struct Query {
    size: u32,
    version: u32,
    kind: u32,
    pad: u32,
    formats: [[u32; 30]; 2],
    count: u32,
    blocks: *mut Block,
}
#[repr(C)]
struct Update {
    size: u32,
    version: u32,
    operation: u32,
    flags: u32,
    count: u32,
    blocks: *mut Block,
}
const _: () = {
    assert!(size_of::<Adapter>() == 320 && size_of::<Display>() == 200);
    assert!(size_of::<Block>() == 144 && size_of::<Query>() == 272 && size_of::<Update>() == 32);
};

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

pub(super) struct Pipe {
    _library: Library,
    api: Handle,
    close: Close,
    output: Handle,
    query: Call<Query>,
    update: Call<Update>,
    block: u32,
    pub edge: usize,
    panel: BuiltInDisplay,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.api);
        }
    }
}

fn check(rc: u32) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("Intel display driver: 0x{rc:X}"))
    }
}

fn enumerate(call: Enumerate, parent: Handle) -> Result<Vec<Handle>, String> {
    let mut n = 0;
    check(unsafe { call(parent, &mut n, null_mut()) })?;
    if n == 0 || n > 256 {
        return Err("No usable Intel outputs".into());
    }
    let mut handles = vec![null_mut(); n as usize];
    check(unsafe { call(parent, &mut n, handles.as_mut_ptr()) })?;
    handles.truncate(n as usize);
    handles.retain(|h| !h.is_null());
    Ok(handles)
}

fn panel() -> Result<BuiltInDisplay, String> {
    let p = win32::find_builtin_display()
        .filter(|p| p.internal_path.as_ref().is_some_and(|s| !s.is_empty()))
        .ok_or("Internal panel inactive")?;
    if !win32::advanced_color_flags(&p).is_some_and(|v| v & 2 == 0) {
        return Err("SDR panel required".into());
    }
    Ok(p)
}

impl Pipe {
    pub fn open() -> Result<Self, String> {
        let panel = panel()?;
        let library = Library(
            unsafe { LoadLibraryExW(w!("ControlLib.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|_| "Intel display driver unavailable")?,
        );
        macro_rules! load {
            ($name:literal,$t:ty) => {{
                let f = unsafe { GetProcAddress(library.0, s!($name)) }
                    .ok_or(concat!("Missing ", $name))?;
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(f) }
            }};
        }
        let init = load!("ctlInit", Init);
        let close = load!("ctlClose", Close);
        let devices = load!("ctlEnumerateDevices", Enumerate);
        let adapter = load!("ctlGetDeviceProperties", Call<Adapter>);
        let outputs = load!("ctlEnumerateDisplayOutputs", Enumerate);
        let display = load!("ctlGetDisplayProperties", Call<Display>);
        let query = load!("ctlPixelTransformationGetConfig", Call<Query>);
        let update = load!("ctlPixelTransformationSetConfig", Call<Update>);
        let mut args = [36, 0, 0x10001, 0, 0, 0, 0, 0, 0];
        let mut api = null_mut();
        check(unsafe { init(args.as_mut_ptr(), &mut api) })?;
        if api.is_null() {
            return Err("Missing Intel API handle".into());
        }
        let mut pipe = Self {
            _library: library,
            api,
            close,
            query,
            update,
            output: null_mut(),
            panel,
            block: 0,
            edge: 0,
        };
        for device in enumerate(devices, api)? {
            let mut luid = LUID::default();
            let mut a = Adapter {
                size: 320,
                version: 0,
                luid: &mut luid,
                id_size: 8,
                rest: [0; 300],
            };
            if unsafe { adapter(device, &mut a) } != 0 || luid != pipe.panel.adapter_luid {
                continue;
            }
            for output in enumerate(outputs, device)? {
                let mut d = Display {
                    size: 200,
                    version: 0,
                    target: 0,
                    other: [0; 36],
                    flags: 0,
                    rest: [0; 148],
                };
                if unsafe { display(output, &mut d) } == 0
                    && d.flags & 3 == 3
                    && d.target == pipe.panel.target_id
                {
                    pipe.output = output;
                    let blocks = pipe.blocks(CAPABILITY)?;
                    let lut = blocks
                        .iter()
                        .find(|b| b.kind == LUT && (2..=17).contains(&b.edge))
                        .ok_or("No compatible 3D LUT")?;
                    pipe.block = lut.id;
                    pipe.edge = lut.edge as usize;
                    return Ok(pipe);
                }
            }
        }
        Err("No matching Intel internal panel".into())
    }

    pub fn path(&self) -> &str {
        self.panel.internal_path.as_deref().unwrap()
    }

    fn query(&self, kind: u32, blocks: &mut [Block]) -> Result<usize, String> {
        let mut args = Query {
            size: 272,
            version: 0,
            kind,
            pad: 0,
            formats: [[0; 30]; 2],
            count: blocks.len() as u32,
            blocks: if blocks.is_empty() {
                null_mut()
            } else {
                blocks.as_mut_ptr()
            },
        };
        for format in &mut args.formats {
            format[0] = 120;
            format[8] = 72;
        }
        check(unsafe { (self.query)(self.output, &mut args) })?;
        if !blocks.is_empty() && args.count as usize != blocks.len() {
            return Err("Display blocks changed".into());
        }
        Ok(args.count as usize)
    }

    fn blocks(&self, kind: u32) -> Result<Vec<Block>, String> {
        let count = self.query(kind, &mut [])?;
        if count > 128 {
            return Err("Invalid display block count".into());
        }
        let mut blocks: Vec<_> = (0..count)
            .map(|_| Block {
                size: 144,
                ..unsafe { std::mem::zeroed() }
            })
            .collect();
        if !blocks.is_empty() {
            self.query(kind, &mut blocks)?;
        }
        Ok(blocks)
    }

    fn block(&self, data: &mut [[f64; 3]]) -> Block {
        Block {
            size: 144,
            id: self.block,
            kind: LUT,
            config_size: 24,
            edge: self.edge as u32,
            samples: data.as_mut_ptr(),
            ..unsafe { std::mem::zeroed() }
        }
    }

    pub fn current(&self) -> Result<super::Table, String> {
        let mut data = vec![[f64::NAN; 3]; self.edge.pow(3)];
        self.query(CURRENT, &mut [self.block(&mut data)])?;
        if data.iter().flatten().all(|v| (0.0..=1.0).contains(v)) {
            Ok(data)
        } else {
            Err("Could not read active 3D LUT".into())
        }
    }

    pub fn write(&self, values: &mut [[f64; 3]]) -> Result<(), String> {
        let p = panel()?;
        if self.panel.adapter_luid != p.adapter_luid
            || self.panel.target_id != p.target_id
            || self.panel.internal_path != p.internal_path
        {
            return Err("Display changed".into());
        }
        if values.len() != self.edge.pow(3)
            || !values.iter().flatten().all(|v| (0.0..=1.0).contains(v))
        {
            return Err("Invalid 3D LUT".into());
        }
        let mut b = self.block(values);
        let mut args = Update {
            size: 32,
            version: 0,
            operation: 2,
            flags: 0,
            count: 1,
            blocks: &mut b,
        };
        check(unsafe { (self.update)(self.output, &mut args) })
    }
}

#[test]
#[ignore = "requires active Intel SDR panel; no writes"]
fn probe_panel() {
    let pipe = Pipe::open().unwrap();
    println!("3D LUT edge: {}", pipe.edge);
    assert_eq!(pipe.current().unwrap().len(), pipe.edge.pow(3));
}
