//! Host operating system boundary for the fonts of the system, asked for a character the embedded faces lack.
//! DirectWrite on Windows and fontconfig through dlopen on Linux load at the first such character, and each file maps once.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use skrifa::FontRef;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaceStyle {
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_mono: bool,
}

/// A font of the system for a character, mapped for the life of the process, with the bold and the slant the system asks
/// to synthesize on it.
#[derive(Clone, Copy, Debug)]
pub struct SystemFont {
    pub bytes: &'static [u8],
    pub index: u32,
    pub is_emboldened: bool,
    pub skew: f32,
}

pub fn find_system_font(codepoint: u32, style: FaceStyle) -> Option<SystemFont> {
    let file = os::find_font_file(codepoint, style)?;
    let bytes = map_font_file(&file.path)?;
    FontRef::from_index(bytes, file.index).ok()?;
    Some(SystemFont {
        bytes,
        index: file.index,
        is_emboldened: file.is_emboldened,
        skew: file.skew,
    })
}

/// The bytes of the file at `path`, mapped on the first call for that path and kept for the life of the process.
pub fn map_font_file(path: &Path) -> Option<&'static [u8]> {
    static MAPPED_FILES: Mutex<Vec<(PathBuf, &'static [u8])>> = Mutex::new(Vec::new());
    let mut mapped_files = MAPPED_FILES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&(_, bytes)) = mapped_files.iter().find(|(mapped, _)| mapped == path) {
        return Some(bytes);
    }
    let bytes = os::map_file(path)?;
    mapped_files.push((path.to_owned(), bytes));
    Some(bytes)
}

struct FontFile {
    path: PathBuf,
    index: u32,
    is_emboldened: bool,
    skew: f32,
}

#[cfg(windows)]
mod os {
    use std::ffi::{OsString, c_void};
    use std::fs::OpenOptions;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering, fence};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::{mem, ptr, slice};

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
    };
    use windows_sys::core::{GUID, HRESULT};

    use super::{FaceStyle, FontFile};

    const DWRITE_LIBRARY: &str = "dwrite.dll";
    const CREATE_FACTORY_NAME: &[u8] = b"DWriteCreateFactory\0";
    const FACTORY_TYPE_SHARED: u32 = 0;
    const IID_UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
    const IID_TEXT_ANALYSIS_SOURCE: GUID = GUID::from_u128(0x688e1a58_5094_47c8_adc8_fbcea60ae92b);
    const IID_FACTORY_2: GUID = GUID::from_u128(0x0439fc60_ca44_4994_8dee_3a9af7b732ec);
    const IID_LOCAL_FONT_FILE_LOADER: GUID =
        GUID::from_u128(0xb2d9f3ec_c9fe_4a11_a2ec_d86208f7c0a2);
    const S_OK: HRESULT = 0;
    const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as HRESULT;
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    const PROPORTIONAL_FAMILY: &str = "Segoe UI";
    const MONO_FAMILY: &str = "Consolas";
    const FONT_WEIGHT_REGULAR: u32 = 400;
    const FONT_WEIGHT_BOLD: u32 = 700;
    const FONT_STYLE_NORMAL: u32 = 0;
    const FONT_STYLE_ITALIC: u32 = 2;
    const FONT_STRETCH_NORMAL: u32 = 5;
    const READING_DIRECTION_LEFT_TO_RIGHT: u32 = 0;
    const SIMULATIONS_BOLD: u32 = 1;
    const SIMULATIONS_OBLIQUE: u32 = 2;
    // Microsoft gives no slant for its oblique simulation, and this is the one Chrome draws
    const OBLIQUE_SKEW: f32 = 0.25;
    const QUERY_INTERFACE_SLOT: usize = 0;
    const RELEASE_SLOT: usize = 2;
    const GET_SYSTEM_FONT_FALLBACK_SLOT: usize = 26;
    const MAP_CHARACTERS_SLOT: usize = 3;
    const GET_SIMULATIONS_SLOT: usize = 10;
    const CREATE_FONT_FACE_SLOT: usize = 13;
    const GET_FILES_SLOT: usize = 4;
    const GET_INDEX_SLOT: usize = 5;
    const GET_REFERENCE_KEY_SLOT: usize = 3;
    const GET_LOADER_SLOT: usize = 4;
    const GET_FILE_PATH_LENGTH_SLOT: usize = 4;
    const GET_FILE_PATH_SLOT: usize = 5;

    static ANALYSIS_SOURCE_VTABLE: AnalysisSourceVtable = AnalysisSourceVtable {
        query_interface: query_source_interface,
        add_ref: add_source_reference,
        release: release_source,
        get_text_at_position: read_text_at_position,
        get_text_before_position: read_text_before_position,
        get_paragraph_reading_direction: read_reading_direction,
        get_locale_name: read_locale_name,
        get_number_substitution: read_number_substitution,
    };
    static SYSTEM_FALLBACK: OnceLock<Option<Mutex<SystemFallback>>> = OnceLock::new();

    type CreateFactory = unsafe extern "system" fn(u32, *const GUID, *mut *mut c_void) -> HRESULT;
    type ReadObject = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
    type QueryInterface =
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
    type ReadValue = unsafe extern "system" fn(*mut c_void) -> u32;
    type MapCharacters = unsafe extern "system" fn(
        *mut c_void,
        *mut AnalysisSource,
        u32,
        u32,
        *mut c_void,
        *const u16,
        u32,
        u32,
        u32,
        *mut u32,
        *mut *mut c_void,
        *mut f32,
    ) -> HRESULT;
    type ReadFiles = unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut c_void) -> HRESULT;
    type ReadReferenceKey =
        unsafe extern "system" fn(*mut c_void, *mut *const c_void, *mut u32) -> HRESULT;
    type ReadPathLength =
        unsafe extern "system" fn(*mut c_void, *const c_void, u32, *mut u32) -> HRESULT;
    type ReadPath =
        unsafe extern "system" fn(*mut c_void, *const c_void, u32, *mut u16, u32) -> HRESULT;
    type SourceText =
        unsafe extern "system" fn(*mut AnalysisSource, u32, *mut *const u16, *mut u32) -> HRESULT;

    pub(super) fn find_font_file(codepoint: u32, style: FaceStyle) -> Option<FontFile> {
        let fallback = SYSTEM_FALLBACK.get_or_init(create_fallback).as_ref()?;
        let fallback = fallback.lock().unwrap_or_else(PoisonError::into_inner);
        // @SAFETY The objects of the fallback live for the process, and the lock lets one thread at a time call them
        unsafe { fallback.find_font_file(codepoint, style) }
    }

    pub(super) fn map_file(path: &Path) -> Option<&'static [u8]> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(path)
            .ok()?;
        let len = usize::try_from(file.metadata().ok()?.len())
            .ok()
            .filter(|&len| len > 0)?;
        // @SAFETY A read only view of an open file of `len` bytes. The handles of the file and of the mapping close once
        // the view is mapped, which keeps the view, and the share mode lets the file be renamed, replaced or deleted
        unsafe {
            let mapping = CreateFileMappingW(
                file.as_raw_handle(),
                ptr::null(),
                PAGE_READONLY,
                0,
                0,
                ptr::null(),
            );
            if mapping.is_null() {
                return None;
            }
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            CloseHandle(mapping);
            if view.Value.is_null() {
                return None;
            }
            Some(slice::from_raw_parts(view.Value.cast::<u8>(), len))
        }
    }

    struct SystemFallback {
        _factory: ComObject,
        fallback: ComObject,
        locale: Vec<u16>,
    }

    // @SAFETY The objects come from a shared DirectWrite factory, and the Mutex around them lets one thread at a time call them
    unsafe impl Send for SystemFallback {}

    impl SystemFallback {
        // @SAFETY The fallback is a live IDWriteFontFallback
        unsafe fn find_font_file(&self, codepoint: u32, style: FaceStyle) -> Option<FontFile> {
            let ch = char::from_u32(codepoint)?;
            let family = if style.is_mono {
                MONO_FAMILY
            } else {
                PROPORTIONAL_FAMILY
            };
            let family: Vec<u16> = family.encode_utf16().chain([0]).collect();
            let mut text = [0u16; 2];
            let text_len = ch.encode_utf16(&mut text).len() as u32;
            let source = Box::into_raw(Box::new(AnalysisSource {
                vtable: &ANALYSIS_SOURCE_VTABLE,
                references: AtomicU32::new(1),
                text,
                text_len,
                locale: self.locale.as_ptr(),
            }));
            let weight = if style.is_bold {
                FONT_WEIGHT_BOLD
            } else {
                FONT_WEIGHT_REGULAR
            };
            let font_style = if style.is_italic {
                FONT_STYLE_ITALIC
            } else {
                FONT_STYLE_NORMAL
            };
            let (mut mapped_len, mut font, mut scale) = (0u32, ptr::null_mut(), 0f32);
            // @SAFETY The source, the family and the out pointers outlive the call. The query drops its reference to the
            // source after it, and a reference DirectWrite still holds keeps the source alive until its Release
            let result = unsafe {
                let map_characters: MapCharacters = self.fallback.read_method(MAP_CHARACTERS_SLOT);
                let result = map_characters(
                    self.fallback.0,
                    source,
                    0,
                    text_len,
                    ptr::null_mut(),
                    family.as_ptr(),
                    weight,
                    font_style,
                    FONT_STRETCH_NORMAL,
                    &raw mut mapped_len,
                    &raw mut font,
                    &raw mut scale,
                );
                release_source(source);
                result
            };
            let font = ComObject::new(font)?;
            if result < 0 || mapped_len < text_len {
                return None;
            }
            // @SAFETY Each object is live while its ComObject is, and the key belongs to the file, which outlives its use
            unsafe {
                let read_simulations: ReadValue = font.read_method(GET_SIMULATIONS_SLOT);
                let simulations = read_simulations(font.0);
                let face = font.read_object(CREATE_FONT_FACE_SLOT)?;
                let read_files: ReadFiles = face.read_method(GET_FILES_SLOT);
                let mut file_count = 0u32;
                if read_files(face.0, &raw mut file_count, ptr::null_mut()) < 0 || file_count != 1 {
                    return None;
                }
                let mut file = ptr::null_mut();
                let result = read_files(face.0, &raw mut file_count, &raw mut file);
                let file = ComObject::new(file)?;
                if result < 0 {
                    return None;
                }
                let read_index: ReadValue = face.read_method(GET_INDEX_SLOT);
                let index = read_index(face.0);
                let read_key: ReadReferenceKey = file.read_method(GET_REFERENCE_KEY_SLOT);
                let (mut key, mut key_size) = (ptr::null(), 0u32);
                if read_key(file.0, &raw mut key, &raw mut key_size) < 0 {
                    return None;
                }
                let loader = file.read_object(GET_LOADER_SLOT)?;
                let local_loader = loader.query_interface(&IID_LOCAL_FONT_FILE_LOADER)?;
                let read_path_len: ReadPathLength =
                    local_loader.read_method(GET_FILE_PATH_LENGTH_SLOT);
                let mut path_len = 0u32;
                if read_path_len(local_loader.0, key, key_size, &raw mut path_len) < 0 {
                    return None;
                }
                let path_capacity = path_len.checked_add(1)?;
                let mut path = vec![0u16; path_capacity as usize];
                let read_path: ReadPath = local_loader.read_method(GET_FILE_PATH_SLOT);
                if read_path(
                    local_loader.0,
                    key,
                    key_size,
                    path.as_mut_ptr(),
                    path_capacity,
                ) < 0
                {
                    return None;
                }
                path.truncate(path_len as usize);
                Some(FontFile {
                    path: PathBuf::from(OsString::from_wide(&path)),
                    index,
                    is_emboldened: simulations & SIMULATIONS_BOLD != 0,
                    skew: if simulations & SIMULATIONS_OBLIQUE != 0 {
                        OBLIQUE_SKEW
                    } else {
                        0.0
                    },
                })
            }
        }
    }

    struct ComObject(*mut c_void);

    impl ComObject {
        fn new(object: *mut c_void) -> Option<Self> {
            (!object.is_null()).then(|| Self(object))
        }

        // @SAFETY `T` is the type of the method at `slot` of the vtable of the object
        unsafe fn read_method<T: Copy>(&self, slot: usize) -> T {
            // @SAFETY A COM object starts with the pointer to its vtable, an array of pointers to its methods
            unsafe { *(*self.0.cast::<*const T>()).add(slot) }
        }

        // @SAFETY The method at `slot` takes an out pointer to an object and returns an HRESULT
        unsafe fn read_object(&self, slot: usize) -> Option<ComObject> {
            let mut object = ptr::null_mut();
            // @SAFETY The out pointer outlives the call, and the object it receives is released by its ComObject
            let result = unsafe {
                let read: ReadObject = self.read_method(slot);
                read(self.0, &raw mut object)
            };
            let object = ComObject::new(object)?;
            (result >= 0).then_some(object)
        }

        fn query_interface(&self, iid: &GUID) -> Option<ComObject> {
            let mut object = ptr::null_mut();
            // @SAFETY Every COM object has QueryInterface at slot 0, and its out pointer outlives the call
            let result = unsafe {
                let query: QueryInterface = self.read_method(QUERY_INTERFACE_SLOT);
                query(self.0, iid, &raw mut object)
            };
            let object = ComObject::new(object)?;
            (result >= 0).then_some(object)
        }
    }

    impl Drop for ComObject {
        fn drop(&mut self) {
            // @SAFETY Every COM object has Release at slot 2, and the ComObject holds one reference to the object
            unsafe {
                let release: ReadValue = self.read_method(RELEASE_SLOT);
                release(self.0);
            }
        }
    }

    // @PERF dwrite.dll loads on the first character the faces lack, so a window with text they cover loads no font of the system
    fn create_fallback() -> Option<Mutex<SystemFallback>> {
        let library_name: Vec<u16> = DWRITE_LIBRARY.encode_utf16().chain([0]).collect();
        let mut locale = vec![0u16; LOCALE_NAME_MAX_LENGTH];
        // @SAFETY The library name ends in a null, the procedure has the signature of DWriteCreateFactory, the out
        // pointers outlive the calls, and the locale buffer holds the length it is given
        unsafe {
            let library = LoadLibraryExW(
                library_name.as_ptr(),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if library.is_null() {
                return None;
            }
            let procedure = GetProcAddress(library, CREATE_FACTORY_NAME.as_ptr())?;
            let create_factory: CreateFactory = mem::transmute(procedure);
            let mut factory = ptr::null_mut();
            let result = create_factory(FACTORY_TYPE_SHARED, &IID_FACTORY_2, &raw mut factory);
            let factory = ComObject::new(factory)?;
            if result < 0 {
                return None;
            }
            let fallback = factory.read_object(GET_SYSTEM_FONT_FALLBACK_SLOT)?;
            let locale_len = GetUserDefaultLocaleName(locale.as_mut_ptr(), locale.len() as i32);
            locale.truncate(usize::try_from(locale_len).unwrap_or(0).max(1));
            *locale.last_mut()? = 0;
            Some(Mutex::new(SystemFallback {
                _factory: factory,
                fallback,
                locale,
            }))
        }
    }

    #[rustfmt::skip]
    #[repr(C)]
    struct AnalysisSource {
        vtable     : *const AnalysisSourceVtable,
        references : AtomicU32,
        text       : [u16; 2],
        text_len   : u32,
        locale     : *const u16,
    }

    #[rustfmt::skip]
    #[repr(C)]
    struct AnalysisSourceVtable {
        query_interface                 : unsafe extern "system" fn(*mut AnalysisSource, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref                         : unsafe extern "system" fn(*mut AnalysisSource) -> u32,
        release                         : unsafe extern "system" fn(*mut AnalysisSource) -> u32,
        get_text_at_position            : SourceText,
        get_text_before_position        : SourceText,
        get_paragraph_reading_direction : unsafe extern "system" fn(*mut AnalysisSource) -> u32,
        get_locale_name                 : unsafe extern "system" fn(*mut AnalysisSource, u32, *mut u32, *mut *const u16) -> HRESULT,
        get_number_substitution         : unsafe extern "system" fn(*mut AnalysisSource, u32, *mut u32, *mut *mut c_void) -> HRESULT,
    }

    fn is_same_guid(left: &GUID, right: &GUID) -> bool {
        (left.data1, left.data2, left.data3, left.data4)
            == (right.data1, right.data2, right.data3, right.data4)
    }

    // @SAFETY DirectWrite calls the methods of the source with the source it was given and with valid out pointers
    unsafe extern "system" fn query_source_interface(
        source: *mut AnalysisSource,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            if is_same_guid(&*iid, &IID_UNKNOWN) || is_same_guid(&*iid, &IID_TEXT_ANALYSIS_SOURCE) {
                add_source_reference(source);
                *object = source.cast();
                S_OK
            } else {
                *object = ptr::null_mut();
                E_NOINTERFACE
            }
        }
    }

    unsafe extern "system" fn add_source_reference(source: *mut AnalysisSource) -> u32 {
        let references = unsafe { &(*source).references };
        references.fetch_add(1, Ordering::Relaxed) + 1
    }

    // @SAFETY The last Release frees the box the query made, after every other thread that held a reference is done with it
    unsafe extern "system" fn release_source(source: *mut AnalysisSource) -> u32 {
        let previous = unsafe { (*source).references.fetch_sub(1, Ordering::Release) };
        if previous == 1 {
            fence(Ordering::Acquire);
            drop(unsafe { Box::from_raw(source) });
        }
        previous - 1
    }

    unsafe extern "system" fn read_text_at_position(
        source: *mut AnalysisSource,
        position: u32,
        text: *mut *const u16,
        text_len: *mut u32,
    ) -> HRESULT {
        unsafe {
            let source = &*source;
            if position < source.text_len {
                *text = source.text.as_ptr().add(position as usize);
                *text_len = source.text_len - position;
            } else {
                *text = ptr::null();
                *text_len = 0;
            }
        }
        S_OK
    }

    unsafe extern "system" fn read_text_before_position(
        source: *mut AnalysisSource,
        position: u32,
        text: *mut *const u16,
        text_len: *mut u32,
    ) -> HRESULT {
        unsafe {
            let source = &*source;
            if position > 0 && position <= source.text_len {
                *text = source.text.as_ptr();
                *text_len = position;
            } else {
                *text = ptr::null();
                *text_len = 0;
            }
        }
        S_OK
    }

    unsafe extern "system" fn read_reading_direction(_source: *mut AnalysisSource) -> u32 {
        READING_DIRECTION_LEFT_TO_RIGHT
    }

    unsafe extern "system" fn read_locale_name(
        source: *mut AnalysisSource,
        position: u32,
        text_len: *mut u32,
        locale: *mut *const u16,
    ) -> HRESULT {
        unsafe {
            *text_len = (*source).text_len.saturating_sub(position);
            *locale = (*source).locale;
        }
        S_OK
    }

    unsafe extern "system" fn read_number_substitution(
        source: *mut AnalysisSource,
        position: u32,
        text_len: *mut u32,
        substitution: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            *text_len = (*source).text_len.saturating_sub(position);
            *substitution = ptr::null_mut();
        }
        S_OK
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::ffi::{CStr, OsStr, c_char, c_int, c_void};
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::{mem, ptr, slice};

    use super::{FaceStyle, FontFile};

    const LIBRARY: &CStr = c"libfontconfig.so.1";
    const FC_FAMILY: &CStr = c"family";
    const FC_WEIGHT: &CStr = c"weight";
    const FC_SLANT: &CStr = c"slant";
    const FC_OUTLINE: &CStr = c"outline";
    const FC_CHARSET: &CStr = c"charset";
    const FC_FILE: &CStr = c"file";
    const FC_INDEX: &CStr = c"index";
    const FC_EMBOLDEN: &CStr = c"embolden";
    const FC_MATRIX: &CStr = c"matrix";
    const PROPORTIONAL_FAMILY: &CStr = c"sans-serif";
    const MONO_FAMILY: &CStr = c"monospace";
    const FC_WEIGHT_REGULAR: c_int = 80;
    const FC_WEIGHT_BOLD: c_int = 200;
    const FC_SLANT_ROMAN: c_int = 0;
    const FC_SLANT_ITALIC: c_int = 100;
    const FC_TRUE: c_int = 1;
    const FC_MATCH_PATTERN: c_int = 0;
    const FC_RESULT_MATCH: c_int = 0;
    // fontconfig keeps the named instance of a variable font in the high 16 bits of the index
    const FACE_INDEX_MASK: c_int = 0xFFFF;
    const MAX_SKEW: f64 = 1.0;

    static FONTCONFIG: OnceLock<Option<Mutex<Fontconfig>>> = OnceLock::new();

    pub(super) fn find_font_file(codepoint: u32, style: FaceStyle) -> Option<FontFile> {
        let fontconfig = FONTCONFIG.get_or_init(load_fontconfig).as_ref()?;
        let fontconfig = fontconfig.lock().unwrap_or_else(PoisonError::into_inner);
        // @SAFETY The config and the functions come from the loaded library, which stays loaded, and the lock lets one
        // thread at a time call them
        unsafe { fontconfig.find_font_file(codepoint, style) }
    }

    pub(super) fn map_file(path: &Path) -> Option<&'static [u8]> {
        let file = File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if len == 0 {
            return None;
        }
        // @SAFETY A private read only mapping of an open file, kept for the process after the file closes. A file
        // replaced by rename keeps the mapping, and one truncated in place raises SIGBUS at the next read past its end
        unsafe {
            let address = libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            );
            if address == libc::MAP_FAILED {
                return None;
            }
            Some(slice::from_raw_parts(address.cast::<u8>(), len))
        }
    }

    struct Fontconfig {
        config: *mut c_void,
        functions: Functions,
    }

    // @SAFETY The config is used only under the Mutex around it, one thread at a time
    unsafe impl Send for Fontconfig {}

    impl Fontconfig {
        // @SAFETY The config is live and the functions have the signatures of fontconfig
        unsafe fn find_font_file(&self, codepoint: u32, style: FaceStyle) -> Option<FontFile> {
            let functions = &self.functions;
            let family = if style.is_mono {
                MONO_FAMILY
            } else {
                PROPORTIONAL_FAMILY
            };
            let weight = if style.is_bold {
                FC_WEIGHT_BOLD
            } else {
                FC_WEIGHT_REGULAR
            };
            let slant = if style.is_italic {
                FC_SLANT_ITALIC
            } else {
                FC_SLANT_ROMAN
            };
            // @SAFETY Every pattern and charset is destroyed by its guard, the charset after the pattern copied it, and
            // the values read from the match belong to it and are copied before its guard drops
            unsafe {
                let pattern =
                    Pattern::new((functions.pattern_create)(), functions.pattern_destroy)?;
                let charset = (functions.charset_create)();
                if charset.is_null() {
                    return None;
                }
                let has_pattern = (functions.pattern_add_string)(
                    pattern.0,
                    FC_FAMILY.as_ptr(),
                    family.as_ptr().cast(),
                ) != 0
                    && (functions.pattern_add_integer)(pattern.0, FC_WEIGHT.as_ptr(), weight) != 0
                    && (functions.pattern_add_integer)(pattern.0, FC_SLANT.as_ptr(), slant) != 0
                    && (functions.pattern_add_bool)(pattern.0, FC_OUTLINE.as_ptr(), FC_TRUE) != 0
                    && (functions.charset_add_char)(charset, codepoint) != 0
                    && (functions.pattern_add_charset)(pattern.0, FC_CHARSET.as_ptr(), charset)
                        != 0;
                (functions.charset_destroy)(charset);
                if !has_pattern
                    || (functions.config_substitute)(self.config, pattern.0, FC_MATCH_PATTERN) == 0
                {
                    return None;
                }
                (functions.default_substitute)(pattern.0);
                let mut result = 0;
                let found = Pattern::new(
                    (functions.font_match)(self.config, pattern.0, &raw mut result),
                    functions.pattern_destroy,
                )?;
                let mut covered = ptr::null_mut();
                if (functions.pattern_get_charset)(
                    found.0,
                    FC_CHARSET.as_ptr(),
                    0,
                    &raw mut covered,
                ) != FC_RESULT_MATCH
                    || covered.is_null()
                    || (functions.charset_has_char)(covered, codepoint) == 0
                {
                    return None;
                }
                let mut file = ptr::null();
                if (functions.pattern_get_string)(found.0, FC_FILE.as_ptr(), 0, &raw mut file)
                    != FC_RESULT_MATCH
                    || file.is_null()
                {
                    return None;
                }
                let path = PathBuf::from(OsStr::from_bytes(CStr::from_ptr(file.cast()).to_bytes()));
                let mut index = 0;
                (functions.pattern_get_integer)(found.0, FC_INDEX.as_ptr(), 0, &raw mut index);
                let mut is_emboldened = 0;
                (functions.pattern_get_bool)(
                    found.0,
                    FC_EMBOLDEN.as_ptr(),
                    0,
                    &raw mut is_emboldened,
                );
                let mut matrix: *const FcMatrix = ptr::null();
                let skew = if (functions.pattern_get_matrix)(
                    found.0,
                    FC_MATRIX.as_ptr(),
                    0,
                    &raw mut matrix,
                ) == FC_RESULT_MATCH
                    && !matrix.is_null()
                    && (*matrix).xy.is_finite()
                {
                    (*matrix).xy.clamp(-MAX_SKEW, MAX_SKEW) as f32
                } else {
                    0.0
                };
                Some(FontFile {
                    path,
                    index: u32::try_from(index & FACE_INDEX_MASK).ok()?,
                    is_emboldened: is_emboldened != 0,
                    skew,
                })
            }
        }
    }

    struct Pattern(*mut c_void, unsafe extern "C" fn(*mut c_void));

    impl Pattern {
        fn new(pattern: *mut c_void, destroy: unsafe extern "C" fn(*mut c_void)) -> Option<Self> {
            (!pattern.is_null()).then(|| Self(pattern, destroy))
        }
    }

    impl Drop for Pattern {
        fn drop(&mut self) {
            // @SAFETY The pattern is live and owned by this guard
            unsafe { (self.1)(self.0) }
        }
    }

    #[repr(C)]
    struct FcMatrix {
        xx: f64,
        xy: f64,
        yx: f64,
        yy: f64,
    }

    #[rustfmt::skip]
    struct Functions {
        init                : unsafe extern "C" fn() -> *mut c_void,
        pattern_create      : unsafe extern "C" fn() -> *mut c_void,
        pattern_destroy     : unsafe extern "C" fn(*mut c_void),
        pattern_add_string  : unsafe extern "C" fn(*mut c_void, *const c_char, *const u8) -> c_int,
        pattern_add_integer : unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int,
        pattern_add_bool    : unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int,
        pattern_add_charset : unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> c_int,
        charset_create      : unsafe extern "C" fn() -> *mut c_void,
        charset_add_char    : unsafe extern "C" fn(*mut c_void, u32) -> c_int,
        charset_has_char    : unsafe extern "C" fn(*mut c_void, u32) -> c_int,
        charset_destroy     : unsafe extern "C" fn(*mut c_void),
        config_substitute   : unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int,
        default_substitute  : unsafe extern "C" fn(*mut c_void),
        font_match          : unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_int) -> *mut c_void,
        pattern_get_string  : unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *const u8) -> c_int,
        pattern_get_integer : unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_int) -> c_int,
        pattern_get_bool    : unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_int) -> c_int,
        pattern_get_matrix  : unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *const FcMatrix) -> c_int,
        pattern_get_charset : unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void) -> c_int,
    }

    // @PERF The library loads on the first character the faces lack, so a window with text they cover loads no fontconfig
    fn load_fontconfig() -> Option<Mutex<Fontconfig>> {
        // @SAFETY The library stays loaded for the process, and each symbol has the signature of its fontconfig function
        unsafe {
            let library = libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if library.is_null() {
                return None;
            }
            let functions = Functions {
                init: find_symbol(library, c"FcInitLoadConfigAndFonts")?,
                pattern_create: find_symbol(library, c"FcPatternCreate")?,
                pattern_destroy: find_symbol(library, c"FcPatternDestroy")?,
                pattern_add_string: find_symbol(library, c"FcPatternAddString")?,
                pattern_add_integer: find_symbol(library, c"FcPatternAddInteger")?,
                pattern_add_bool: find_symbol(library, c"FcPatternAddBool")?,
                pattern_add_charset: find_symbol(library, c"FcPatternAddCharSet")?,
                charset_create: find_symbol(library, c"FcCharSetCreate")?,
                charset_add_char: find_symbol(library, c"FcCharSetAddChar")?,
                charset_has_char: find_symbol(library, c"FcCharSetHasChar")?,
                charset_destroy: find_symbol(library, c"FcCharSetDestroy")?,
                config_substitute: find_symbol(library, c"FcConfigSubstitute")?,
                default_substitute: find_symbol(library, c"FcDefaultSubstitute")?,
                font_match: find_symbol(library, c"FcFontMatch")?,
                pattern_get_string: find_symbol(library, c"FcPatternGetString")?,
                pattern_get_integer: find_symbol(library, c"FcPatternGetInteger")?,
                pattern_get_bool: find_symbol(library, c"FcPatternGetBool")?,
                pattern_get_matrix: find_symbol(library, c"FcPatternGetMatrix")?,
                pattern_get_charset: find_symbol(library, c"FcPatternGetCharSet")?,
            };
            let config = (functions.init)();
            if config.is_null() {
                return None;
            }
            Some(Mutex::new(Fontconfig { config, functions }))
        }
    }

    // @SAFETY `T` is the type of the function the symbol names
    unsafe fn find_symbol<T: Copy>(library: *mut c_void, name: &CStr) -> Option<T> {
        let symbol = unsafe { libc::dlsym(library, name.as_ptr()) };
        (!symbol.is_null()).then(|| unsafe { mem::transmute_copy(&symbol) })
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process, ptr};

    use skrifa::MetadataProvider;

    use super::*;

    const SAMPLE_CODEPOINTS: [u32; 12] = [
        0x4E2D, 0x3042, 0xD55C, 0x0531, 0x10D0, 0x222E, 0x2135, 0x2713, 0x2603, 0x20BF, 0x1D538,
        0x10FFFF,
    ];

    // Catches an answer from the wrong face of a collection or a font that lacks the character, which draws the tofu or
    // a stray glyph of another script. On a machine with no fonts for these characters every query has no answer
    #[test]
    fn every_answer_of_the_system_maps_its_character_in_the_face_it_names() {
        for codepoint in SAMPLE_CODEPOINTS {
            for bits in 0..8u8 {
                let style = FaceStyle {
                    is_bold: bits & 1 != 0,
                    is_italic: bits & 2 != 0,
                    is_mono: bits & 4 != 0,
                };
                let Some(font) = find_system_font(codepoint, style) else {
                    continue;
                };
                let face = FontRef::from_index(font.bytes, font.index).unwrap();
                assert!(
                    face.charmap().map(codepoint).is_some(),
                    "U+{codepoint:04X} in {style:?} names face {} that lacks it",
                    font.index
                );
            }
        }
    }

    // Catches a mapping that reads other bytes than the file, maps an empty file, or maps the same file again on every
    // query, which grows the address space by a font file per character
    #[test]
    fn a_mapped_file_has_the_bytes_of_the_file_and_maps_once() {
        let directory = env::temp_dir().join(format!("nak-fonts-{}", process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("font.bin");
        let bytes: Vec<u8> = (0..70_000u32)
            .map(|index| (index * 31 % 251) as u8)
            .collect();
        fs::write(&path, &bytes).unwrap();
        let empty = directory.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        let mapped = map_font_file(&path).unwrap();
        assert_eq!(mapped, fs::read(&path).unwrap());
        assert!(ptr::eq(mapped, map_font_file(&path).unwrap()));
        assert!(map_font_file(&empty).is_none());
        assert!(map_font_file(&directory.join("missing.bin")).is_none());
        let _ = fs::remove_dir_all(&directory);
    }
}
