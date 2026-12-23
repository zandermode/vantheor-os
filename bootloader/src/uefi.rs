use core::ffi::c_void;
use core::mem::offset_of;
use core::ptr::{NonNull, null_mut, write_bytes};

use vantheor_boot_protocol::{
    Framebuffer, LOADER_CODE, LOADER_DATA, MemoryMap, PIXEL_BGRX, PIXEL_RGBX,
};

use vantheor_bootloader::elf::PAGE_SIZE;

pub type Handle = *mut c_void;
pub type Status = usize;

const ERROR_BIT: Status = 1 << (Status::BITS - 1);
pub const SUCCESS: Status = 0;
pub const LOAD_ERROR: Status = ERROR_BIT | 1;
pub const INVALID_PARAMETER: Status = ERROR_BIT | 2;
pub const BUFFER_TOO_SMALL: Status = ERROR_BIT | 5;
pub const OUT_OF_RESOURCES: Status = ERROR_BIT | 9;

const ALLOCATE_ANY_PAGES: u32 = 0;
const ALLOCATE_ADDRESS: u32 = 2;
const FILE_MODE_READ: u64 = 1;

type Result<T> = core::result::Result<T, Status>;

#[repr(C)]
pub struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const LOADED_IMAGE: Guid = Guid {
    data1: 0x5b1b31a1,
    data2: 0x9562,
    data3: 0x11d2,
    data4: [0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
};

const SIMPLE_FILE_SYSTEM: Guid = Guid {
    data1: 0x964e5b22,
    data2: 0x6459,
    data3: 0x11d2,
    data4: [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
};

const GRAPHICS_OUTPUT: Guid = Guid {
    data1: 0x9042a9de,
    data2: 0x23dc,
    data3: 0x4a38,
    data4: [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a],
};

// ACPI 2.0+ and 1.0 RSDP configuration-table GUIDs from the UEFI specification.
const ACPI_20_TABLE: Guid = Guid {
    data1: 0x8868_e871,
    data2: 0xe4f1,
    data3: 0x11d3,
    data4: [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81],
};

const ACPI_TABLE: Guid = Guid {
    data1: 0xeb9d_2d30,
    data2: 0x2d88,
    data3: 0x11d3,
    data4: [0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d],
};

/// EFI global variable vendor GUID (`SecureBoot`, `SetupMode`, `PK`, `KEK`).
pub const GLOBAL_VARIABLE_GUID: Guid = Guid {
    data1: 0x8be4_df61,
    data2: 0x93ca,
    data3: 0x11d2,
    data4: [0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c],
};
const GLOBAL_VARIABLE: Guid = GLOBAL_VARIABLE_GUID;
/// Image security database GUID (`db`, `dbx`, `dbt`).
pub const IMAGE_SECURITY_DATABASE_GUID: Guid = Guid {
    data1: 0xd719_b2cb,
    data2: 0x3d3a,
    data3: 0x4596,
    data4: [0xa3, 0xbc, 0xda, 0xd0, 0x0e, 0x67, 0x65, 0x6f],
};

#[repr(C)]
struct TableHeader {
    signature: u64,
    revision: u32,
    header_size: u32,
    crc32: u32,
    reserved: u32,
}

// ABI prefixes from the UEFI 2.11 Boot Services and Media Access chapters.
// Unused function pointers occupy one pointer-sized slot each.
#[repr(C)]
pub struct SystemTable {
    header: TableHeader,
    firmware_vendor: *const u16,
    firmware_revision: u32,
    console_handles_and_protocols: [usize; 6],
    runtime_services: *const c_void,
    boot_services: *const BootServices,
    number_of_table_entries: usize,
    configuration_table: *const ConfigurationTable,
}

#[repr(C)]
struct ConfigurationTable {
    vendor_guid: Guid,
    vendor_table: *mut c_void,
}

/// Prefix of the UEFI runtime services table up to `GetVariable`.
#[repr(C)]
struct RuntimeServices {
    header: TableHeader,
    get_time: usize,
    set_time: usize,
    get_wakeup_time: usize,
    set_wakeup_time: usize,
    set_virtual_address_map: usize,
    convert_pointer: usize,
    get_variable: unsafe extern "efiapi" fn(
        *const u16,
        *const Guid,
        *mut u32,
        *mut usize,
        *mut c_void,
    ) -> Status,
    get_next_variable_name: usize,
    set_variable: unsafe extern "efiapi" fn(
        *const u16,
        *const Guid,
        u32,
        usize,
        *mut c_void,
    ) -> Status,
}

#[repr(C)]
struct BootServices {
    header: TableHeader,
    tpl_operations: [usize; 2],
    allocate_pages: unsafe extern "efiapi" fn(u32, u32, usize, *mut u64) -> Status,
    free_pages: unsafe extern "efiapi" fn(u64, usize) -> Status,
    get_memory_map: unsafe extern "efiapi" fn(
        *mut usize,
        *mut c_void,
        *mut usize,
        *mut usize,
        *mut u32,
    ) -> Status,
    allocate_pool: unsafe extern "efiapi" fn(u32, usize, *mut *mut c_void) -> Status,
    free_pool: unsafe extern "efiapi" fn(*mut c_void) -> Status,
    event_and_protocol_operations: [usize; 9],
    handle_protocol: unsafe extern "efiapi" fn(Handle, *const Guid, *mut *mut c_void) -> Status,
    remaining_protocol_and_image_operations: [usize; 9],
    exit_boot_services: unsafe extern "efiapi" fn(Handle, usize) -> Status,
    get_next_monotonic_count: usize,
    stall: usize,
    set_watchdog_timer: usize,
    connect_controller: usize,
    disconnect_controller: usize,
    open_protocol: usize,
    close_protocol: usize,
    open_protocol_information: usize,
    protocols_per_handle: usize,
    locate_handle_buffer: usize,
    locate_protocol:
        unsafe extern "efiapi" fn(*const Guid, *mut c_void, *mut *mut c_void) -> Status,
}

#[repr(C)]
struct GraphicsOutputProtocol {
    query_mode: unsafe extern "efiapi" fn(
        *mut Self,
        u32,
        *mut usize,
        *mut *mut GraphicsOutputModeInformation,
    ) -> Status,
    set_mode: unsafe extern "efiapi" fn(*mut Self, u32) -> Status,
    blt: usize,
    mode: *mut GraphicsOutputMode,
}

#[repr(C)]
struct GraphicsOutputMode {
    max_mode: u32,
    current_mode: u32,
    info: *mut GraphicsOutputModeInformation,
    size_of_info: usize,
    frame_buffer_base: u64,
    frame_buffer_size: usize,
}

#[repr(C)]
struct GraphicsOutputModeInformation {
    version: u32,
    horizontal_resolution: u32,
    vertical_resolution: u32,
    pixel_format: u32,
    pixel_information: [u32; 4],
    pixels_per_scan_line: u32,
}

const PIXEL_RED_GREEN_BLUE_RESERVED: u32 = 0;
const PIXEL_BLUE_GREEN_RED_RESERVED: u32 = 1;

#[repr(C)]
struct LoadedImageProtocol {
    revision: u32,
    parent_handle: Handle,
    system_table: *const SystemTable,
    device_handle: Handle,
}

#[repr(C)]
struct SimpleFileSystemProtocol {
    revision: u64,
    open_volume: unsafe extern "efiapi" fn(*mut Self, *mut *mut FileProtocol) -> Status,
}

#[repr(C)]
struct FileProtocol {
    revision: u64,
    open: unsafe extern "efiapi" fn(*mut Self, *mut *mut Self, *const u16, u64, u64) -> Status,
    close: unsafe extern "efiapi" fn(*mut Self) -> Status,
    delete: usize,
    read: unsafe extern "efiapi" fn(*mut Self, *mut usize, *mut c_void) -> Status,
    write: usize,
    get_position: unsafe extern "efiapi" fn(*mut Self, *mut u64) -> Status,
    set_position: unsafe extern "efiapi" fn(*mut Self, u64) -> Status,
}

const _: () = {
    assert!(offset_of!(SystemTable, boot_services) == 96);
    assert!(offset_of!(SystemTable, number_of_table_entries) == 104);
    assert!(offset_of!(SystemTable, configuration_table) == 112);
    assert!(offset_of!(BootServices, allocate_pages) == 40);
    assert!(offset_of!(BootServices, get_memory_map) == 56);
    assert!(offset_of!(BootServices, handle_protocol) == 152);
    assert!(offset_of!(BootServices, exit_boot_services) == 232);
    assert!(offset_of!(BootServices, locate_protocol) == 320);
    assert!(offset_of!(LoadedImageProtocol, device_handle) == 24);
    assert!(offset_of!(FileProtocol, set_position) == 56);
    assert!(offset_of!(RuntimeServices, get_variable) == 72);
    assert!(offset_of!(RuntimeServices, get_next_variable_name) == 80);
    assert!(offset_of!(RuntimeServices, set_variable) == 88);
};

/// Attributes for a non-volatile runtime variable (Secure Boot key stores).
pub const VARIABLE_NON_VOLATILE: u32 = 1;
pub const VARIABLE_BOOTSERVICE_ACCESS: u32 = 2;
pub const VARIABLE_RUNTIME_ACCESS: u32 = 4;
pub const VARIABLE_TIME_BASED_AUTHENTICATED_WRITE_ACCESS: u32 = 0x20;

/// Secure Boot and Setup Mode values read from firmware variables.
#[derive(Clone, Copy)]
pub struct SecureBoot {
    pub enabled: Option<u8>,
    pub setup: Option<u8>,
}

#[derive(Clone, Copy)]
pub struct Firmware {
    image: Handle,
    services: *const BootServices,
    runtime_services: *const RuntimeServices,
    acpi_rsdp: u64,
}

fn same_guid(left: &Guid, right: &Guid) -> bool {
    left.data1 == right.data1
        && left.data2 == right.data2
        && left.data3 == right.data3
        && left.data4 == right.data4
}

/// Scans the UEFI configuration table for an ACPI RSDP pointer.
unsafe fn find_acpi_rsdp(system_table: *const SystemTable) -> u64 {
    // SAFETY: The caller passes the live system table; firmware owns the entries.
    unsafe {
        let count = (*system_table).number_of_table_entries;
        let table = (*system_table).configuration_table;
        if table.is_null() {
            return 0;
        }
        for index in 0..count {
            let entry = &*table.add(index);
            if same_guid(&entry.vendor_guid, &ACPI_20_TABLE)
                || same_guid(&entry.vendor_guid, &ACPI_TABLE)
            {
                return entry.vendor_table as u64;
            }
        }
        0
    }
}

impl Firmware {
    /// The firmware must have passed a valid system table and live image handle.
    pub unsafe fn from_entry(image: Handle, system_table: *const SystemTable) -> Result<Self> {
        if image.is_null() || system_table.is_null() {
            return Err(INVALID_PARAMETER);
        }
        let services = unsafe { (*system_table).boot_services };
        if services.is_null() {
            return Err(INVALID_PARAMETER);
        }
        // SAFETY: The system table is live and its configuration table is owned by firmware.
        let acpi_rsdp = unsafe { find_acpi_rsdp(system_table) };
        let runtime_services = unsafe { (*system_table).runtime_services as *const RuntimeServices };
        Ok(Self {
            image,
            services,
            runtime_services,
            acpi_rsdp,
        })
    }

    /// Reads an EFI global boolean variable (`SecureBoot`, `SetupMode`).
    fn read_global_bool(&self, name: &[u16]) -> Option<u8> {
        if self.runtime_services.is_null() {
            return None;
        }
        // SAFETY: The runtime services table is firmware-owned and live before
        // ExitBootServices; only the prefix through GetVariable is read.
        let runtime = unsafe { &*self.runtime_services };
        let mut attributes = 0u32;
        let mut size = 1usize;
        let mut value = 0u8;
        // SAFETY: The name is NUL-terminated UTF-16, `size` matches the one-byte
        // buffer and the vendor GUID outlives the call.
        let status = unsafe {
            (runtime.get_variable)(
                name.as_ptr(),
                &GLOBAL_VARIABLE,
                &mut attributes,
                &mut size,
                &mut value as *mut u8 as *mut c_void,
            )
        };
        if status == SUCCESS && size == 1 {
            Some(value)
        } else {
            None
        }
    }

    /// Writes an EFI variable, used to enroll Secure Boot key stores while the
    /// firmware is in Setup Mode.
    pub fn set_variable(
        &self,
        name: &[u16],
        vendor: &Guid,
        attributes: u32,
        data: &[u8],
    ) -> Status {
        if self.runtime_services.is_null() || name.last() != Some(&0) {
            return INVALID_PARAMETER;
        }
        // SAFETY: The runtime services table is firmware-owned and live before
        // ExitBootServices; the name is NUL-terminated and `data` outlives the call.
        let runtime = unsafe { &*self.runtime_services };
        unsafe {
            (runtime.set_variable)(
                name.as_ptr(),
                vendor,
                attributes,
                data.len(),
                data.as_ptr() as *mut c_void,
            )
        }
    }

    /// Firmware Secure Boot and Setup Mode state, when the variables exist.
    pub fn secure_boot(&self) -> SecureBoot {
        const SECURE_BOOT: [u16; 11] = [
            b'S' as u16, b'e' as u16, b'c' as u16, b'u' as u16, b'r' as u16, b'e' as u16,
            b'B' as u16, b'o' as u16, b'o' as u16, b't' as u16, 0,
        ];
        const SETUP_MODE: [u16; 10] = [
            b'S' as u16, b'e' as u16, b't' as u16, b'u' as u16, b'p' as u16, b'M' as u16,
            b'o' as u16, b'd' as u16, b'e' as u16, 0,
        ];
        SecureBoot {
            enabled: self.read_global_bool(&SECURE_BOOT),
            setup: self.read_global_bool(&SETUP_MODE),
        }
    }

    /// Physical RSDP address published through the UEFI configuration table.
    pub fn acpi_rsdp(&self) -> u64 {
        self.acpi_rsdp
    }

    fn protocol<T>(self, handle: Handle, guid: &Guid) -> Result<NonNull<T>> {
        let mut interface = null_mut();
        check(unsafe { ((*self.services).handle_protocol)(handle, guid, &mut interface) })?;
        NonNull::new(interface.cast()).ok_or(LOAD_ERROR)
    }

    pub fn open_boot_volume(self) -> Result<File> {
        let loaded: NonNull<LoadedImageProtocol> = self.protocol(self.image, &LOADED_IMAGE)?;
        let device_handle = unsafe { (*loaded.as_ptr()).device_handle };
        let fs: NonNull<SimpleFileSystemProtocol> =
            self.protocol(device_handle, &SIMPLE_FILE_SYSTEM)?;
        let mut root = null_mut();
        check(unsafe { ((*fs.as_ptr()).open_volume)(fs.as_ptr(), &mut root) })?;
        Ok(File(NonNull::new(root).ok_or(LOAD_ERROR)?))
    }

    /// Selects the largest supported linear GOP mode and reports its layout.
    ///
    /// Under VMware the guest is displayed 1:1 inside the host window, so a
    /// 1920x1200 mode is taller than a 1080p host window and clips the bottom
    /// of the desktop (including the dock). Cap the search to 1366x768 there;
    /// QEMU keeps the full 1920x1200 mode the layout tests expect.
    pub fn configure_display(self) -> Result<Framebuffer> {
        let mut interface = null_mut();
        check(unsafe {
            ((*self.services).locate_protocol)(&GRAPHICS_OUTPUT, null_mut(), &mut interface)
        })?;
        let gop = NonNull::new(interface.cast::<GraphicsOutputProtocol>()).ok_or(LOAD_ERROR)?;
        let gop_ptr = gop.as_ptr();
        let mode = unsafe { (*gop_ptr).mode.as_mut().ok_or(LOAD_ERROR)? };
        let (max_width, max_height) = if Self::hypervisor_vendor_is_vmware() {
            (1366, 768)
        } else {
            (1920, 1200)
        };
        let mut best: Option<(u64, u32)> = None;
        for index in 0..mode.max_mode {
            let mut size = 0usize;
            let mut info: *mut GraphicsOutputModeInformation = null_mut();
            let status = unsafe { ((*gop_ptr).query_mode)(gop_ptr, index, &mut size, &mut info) };
            if status != SUCCESS || info.is_null() {
                continue;
            }
            let info = unsafe { &*info };
            let supported = matches!(
                info.pixel_format,
                PIXEL_RED_GREEN_BLUE_RESERVED | PIXEL_BLUE_GREEN_RED_RESERVED
            );
            if !supported
                || info.horizontal_resolution < 640
                || info.vertical_resolution < 480
                || info.horizontal_resolution > max_width
                || info.vertical_resolution > max_height
                || info.pixels_per_scan_line < info.horizontal_resolution
            {
                continue;
            }
            let area = u64::from(info.horizontal_resolution) * u64::from(info.vertical_resolution);
            if match best {
                Some((best_area, _)) => area > best_area,
                None => true,
            } {
                best = Some((area, index));
            }
        }
        let (_, index) = best.ok_or(LOAD_ERROR)?;
        if index != mode.current_mode {
            check(unsafe { ((*gop_ptr).set_mode)(gop_ptr, index) })?;
        }
        let info = unsafe { &*mode.info };
        let display = Framebuffer {
            address: mode.frame_buffer_base,
            width: info.horizontal_resolution,
            height: info.vertical_resolution,
            stride: info.pixels_per_scan_line,
            pixel_format: match info.pixel_format {
                PIXEL_BLUE_GREEN_RED_RESERVED => PIXEL_BGRX,
                _ => PIXEL_RGBX,
            },
        };
        let minimum = u64::from(display.stride) * u64::from(display.height) * 4;
        if !display.valid_layout() || (mode.frame_buffer_size as u64) < minimum {
            return Err(LOAD_ERROR);
        }
        Ok(display)
    }

    pub fn allocate_data(self, pages: usize) -> Result<Pages> {
        self.allocate_pages(ALLOCATE_ANY_PAGES, LOADER_DATA, pages, 0)
    }

    pub fn allocate_kernel(self, address: u64, pages: usize) -> Result<Pages> {
        self.allocate_pages(ALLOCATE_ADDRESS, LOADER_CODE, pages, address)
    }

    /// True when the CPUID hypervisor leaf reports VMware. Used only to pick a
    /// display mode that fits the VMware host window.
    fn hypervisor_vendor_is_vmware() -> bool {
        use core::arch::x86_64::__cpuid;
        // SAFETY: CPUID is available on every x86_64 CPU and leaf 1 exists.
        let leaf1 = unsafe { __cpuid(1) };
        if leaf1.ecx & (1 << 31) == 0 {
            return false;
        }
        let hyper = unsafe { __cpuid(0x4000_0000) };
        let mut vendor = [0u8; 12];
        vendor[0..4].copy_from_slice(&hyper.ebx.to_le_bytes());
        vendor[4..8].copy_from_slice(&hyper.ecx.to_le_bytes());
        vendor[8..12].copy_from_slice(&hyper.edx.to_le_bytes());
        &vendor == b"VMwareVMware"
    }

    fn allocate_pages(
        self,
        method: u32,
        kind: u32,
        count: usize,
        mut address: u64,
    ) -> Result<Pages> {
        let byte_len = count
            .checked_mul(PAGE_SIZE)
            .filter(|size| *size != 0)
            .ok_or(OUT_OF_RESOURCES)?;
        check(unsafe { ((*self.services).allocate_pages)(method, kind, count, &mut address) })?;
        let allocation = Pages {
            firmware: self,
            address,
            count,
        };
        if address == 0
            || address % PAGE_SIZE as u64 != 0
            || address.checked_add(byte_len as u64).is_none()
        {
            return Err(LOAD_ERROR);
        }
        Ok(allocation)
    }

    pub fn allocate_buffer(self, byte_len: usize) -> Result<Buffer> {
        let mut buffer = null_mut();
        check(unsafe { ((*self.services).allocate_pool)(LOADER_DATA, byte_len, &mut buffer) })?;
        let pointer = NonNull::new(buffer.cast()).ok_or(OUT_OF_RESOURCES)?;
        Ok(Buffer {
            firmware: self,
            pointer,
            byte_len,
        })
    }

    // A query uses a zero-sized buffer to learn the current map size.
    pub fn memory_map_size(self) -> Result<usize> {
        match self.get_memory_map(0, 0) {
            Err(MapError::TooSmall(required)) => Ok(required),
            Err(MapError::Firmware(status)) => Err(status),
            Ok(_) => Err(LOAD_ERROR),
        }
    }

    pub fn memory_map(
        self,
        buffer: &mut Pages,
    ) -> core::result::Result<(MemoryMap, usize), MapError> {
        self.get_memory_map(buffer.address, buffer.byte_len())
    }

    fn get_memory_map(
        self,
        address: u64,
        capacity: usize,
    ) -> core::result::Result<(MemoryMap, usize), MapError> {
        let mut byte_len = capacity;
        let mut key = 0;
        let mut descriptor_size = 0;
        let mut descriptor_version = 0;
        let status = unsafe {
            ((*self.services).get_memory_map)(
                &mut byte_len,
                address as *mut c_void,
                &mut key,
                &mut descriptor_size,
                &mut descriptor_version,
            )
        };
        if status == BUFFER_TOO_SMALL {
            return Err(MapError::TooSmall(byte_len));
        }
        check(status).map_err(MapError::Firmware)?;
        let memory_map = MemoryMap {
            address,
            byte_len: byte_len as u64,
            descriptor_size: descriptor_size as u64,
            descriptor_version,
            reserved: 0,
        };
        if byte_len > capacity || !memory_map.valid_layout() {
            return Err(MapError::Firmware(LOAD_ERROR));
        }
        Ok((memory_map, key))
    }

    /// On success all handles, protocols and boot-service calls become invalid.
    pub unsafe fn exit(self, key: usize) -> Result<()> {
        check(unsafe { ((*self.services).exit_boot_services)(self.image, key) })
    }
}

pub enum MapError {
    TooSmall(usize),
    Firmware(Status),
}

pub struct File(NonNull<FileProtocol>);

impl File {
    pub fn open(&self, path: &[u16]) -> Result<File> {
        if path.last() != Some(&0) {
            return Err(INVALID_PARAMETER);
        }
        let pointer = self.0.as_ptr();
        let mut child = null_mut();
        check(unsafe { ((*pointer).open)(pointer, &mut child, path.as_ptr(), FILE_MODE_READ, 0) })?;
        Ok(File(NonNull::new(child).ok_or(LOAD_ERROR)?))
    }

    pub fn size_and_rewind(&mut self) -> Result<u64> {
        let pointer = self.0.as_ptr();
        let mut size = 0;
        unsafe {
            check(((*pointer).set_position)(pointer, u64::MAX))?;
            check(((*pointer).get_position)(pointer, &mut size))?;
            check(((*pointer).set_position)(pointer, 0))?;
        }
        Ok(size)
    }

    pub fn read_exact<'a>(&mut self, buffer: &'a mut Buffer) -> Result<&'a [u8]> {
        let pointer = self.0.as_ptr();
        let mut initialized = 0;
        while initialized < buffer.byte_len {
            let remaining = buffer.byte_len - initialized;
            let mut read = remaining;
            unsafe {
                check(((*pointer).read)(
                    pointer,
                    &mut read,
                    buffer.pointer.as_ptr().add(initialized).cast(),
                ))?;
            }
            if read == 0 || read > remaining {
                return Err(LOAD_ERROR);
            }
            initialized += read;
        }
        // Successful reads have now initialized every byte in the returned region.
        Ok(unsafe { core::slice::from_raw_parts(buffer.pointer.as_ptr(), initialized) })
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let pointer = self.0.as_ptr();
        unsafe {
            ((*pointer).close)(pointer);
        }
    }
}

pub struct Pages {
    firmware: Firmware,
    address: u64,
    count: usize,
}

impl Pages {
    pub fn address(&self) -> u64 {
        self.address
    }

    fn byte_len(&self) -> usize {
        self.count * PAGE_SIZE
    }

    pub fn zero(&mut self) {
        // Firmware handed the loader exclusive access to the identity-mapped pages.
        unsafe {
            write_bytes(self.address as *mut u8, 0, self.byte_len());
        }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        unsafe {
            ((*self.firmware.services).free_pages)(self.address, self.count);
        }
    }
}

pub struct Buffer {
    firmware: Firmware,
    pointer: NonNull<u8>,
    byte_len: usize,
}

impl Buffer {
    /// Mutable view of the pool allocation for callers that fill it themselves.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: the allocation covers `byte_len` bytes and is owned by this Buffer.
        unsafe { core::slice::from_raw_parts_mut(self.pointer.as_ptr(), self.byte_len) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            ((*self.firmware.services).free_pool)(self.pointer.as_ptr().cast());
        }
    }
}

fn check(status: Status) -> Result<()> {
    if status == SUCCESS {
        Ok(())
    } else {
        Err(status)
    }
}
