//! Libraries that only one of the programs needs, loaded from System32 when it starts working. What
//! `glide-secure.exe` is linked to is loaded into the service as well, and that one draws and presses nothing
//! (CI checks the list).

macro_rules! library {
    ($(#[$doc:meta])* $name:ident, $dll:literal, { $($f:ident: fn($($t:ty),* $(,)?) $(-> $r:ty)?,)* }) => {
        $(#[$doc])*
        #[allow(non_snake_case)]
        #[derive(Clone, Copy)]
        pub struct $name {
            $(pub $f: unsafe extern "system" fn($($t),*) $(-> $r)?,)*
        }

        impl $name {
            pub fn load() -> super::Result<Self> {
                use windows::core::{w, Error, PCSTR};
                use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
                // SAFETY: the library is never unloaded, the names end with 0, and the functions have the types
                // that Windows documents for them.
                unsafe {
                    let lib = LoadLibraryExW(w!($dll), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|e| format!("{}: {e}", $dll))?;
                    Ok($name {
                        $($f: {
                            let f = GetProcAddress(lib, PCSTR(concat!(stringify!($f), "\0").as_ptr())).ok_or_else(|| format!("{}: {}", stringify!($f), Error::from_thread()))?;
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn($($t),*) $(-> $r)?>(f)
                        },)*
                    })
                }
            }
        }
    };
}
pub(super) use library;
