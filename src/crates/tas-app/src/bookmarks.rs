//! Security-scoped bookmarks: they keep access to a folder or file the user picked across launches of the
//! sandboxed (App Store) build. Outside the sandbox the same calls work and change nothing.

#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
mod imp {
    use objc2::runtime::Bool;
    use objc2_foundation::{
        NSData, NSDataBase64DecodingOptions, NSDataBase64EncodingOptions, NSString, NSURL,
        NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions,
    };
    use std::path::{Path, PathBuf};

    /// A base64 bookmark of a folder or file, or `None` if macOS refuses to make one.
    pub fn create(path: &Path) -> Option<String> {
        let url =
            NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path.to_str()?), path.is_dir());
        let data = url
            .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::WithSecurityScope,
                None,
                None,
            )
            .ok()?;
        Some(
            data.base64EncodedStringWithOptions(NSDataBase64EncodingOptions::empty())
                .to_string(),
        )
    }

    /// Resolves a bookmark and starts the access to its folder. The access lasts until the
    /// app exits.
    pub fn resolve(bookmark: &str) -> Option<PathBuf> {
        let data = NSData::initWithBase64EncodedString_options(
            objc2::AnyThread::alloc(),
            &NSString::from_str(bookmark),
            NSDataBase64DecodingOptions::empty(),
        )?;
        let mut stale = Bool::NO;
        // SAFETY: `stale` is a valid pointer for the duration of the call.
        let url = unsafe {
            NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
                &data,
                NSURLBookmarkResolutionOptions::WithSecurityScope,
                None,
                &mut stale,
            )
        }
        .ok()?;
        // SAFETY: a plain message to a file URL. It returns false when there is nothing to start.
        unsafe { url.startAccessingSecurityScopedResource() };
        url.path().map(|p| PathBuf::from(p.to_string()))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::path::{Path, PathBuf};

    pub fn create(_: &Path) -> Option<String> {
        None
    }

    pub fn resolve(_: &str) -> Option<PathBuf> {
        None
    }
}

pub use imp::{create, resolve};
