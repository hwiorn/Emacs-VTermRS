//! Image Storage Module - Memory-efficient handling of large images
//!
//! This module provides:
//! - Size limits to prevent memory exhaustion
//! - Streaming to temp files for large images
//! - FIFO eviction for storage management
//! - Separation of image data from scrollback

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// =============================================================================
// Configuration
// =============================================================================

/// Image handling limits and thresholds
#[derive(Debug, Clone)]
pub struct ImageLimits {
    /// Maximum size for a single image in bytes (default: 50MB)
    pub max_image_size: usize,
    /// Total storage limit for all images (default: 256MB)
    pub total_storage_limit: usize,
    /// Maximum pixels (width * height) for a single image (default: 64M = 8192x8192)
    pub max_pixels: u64,
    /// Threshold below which data is kept inline (default: 1MB)
    pub inline_threshold: usize,
    /// Directory for temporary files (default: system temp dir)
    pub temp_dir: Option<PathBuf>,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_image_size: 50 * 1024 * 1024,       // 50MB
            total_storage_limit: 256 * 1024 * 1024, // 256MB
            max_pixels: 64 * 1024 * 1024,           // 64M pixels
            inline_threshold: 64 * 1024,            // 64KB - SIMD base64 decode in Rust
            temp_dir: None,
        }
    }
}

impl ImageLimits {
    /// Create limits suitable for low-memory environments
    pub fn low_memory() -> Self {
        Self {
            max_image_size: 10 * 1024 * 1024,      // 10MB
            total_storage_limit: 64 * 1024 * 1024, // 64MB
            max_pixels: 16 * 1024 * 1024,          // 16M pixels
            inline_threshold: 256 * 1024,          // 256KB
            temp_dir: None,
        }
    }

    /// Create limits for high-performance environments
    pub fn high_performance() -> Self {
        Self {
            max_image_size: 200 * 1024 * 1024,       // 200MB
            total_storage_limit: 1024 * 1024 * 1024, // 1GB
            max_pixels: 256 * 1024 * 1024,           // 256M pixels
            inline_threshold: 4 * 1024 * 1024,       // 4MB
            temp_dir: None,
        }
    }

    fn get_temp_dir(&self) -> PathBuf {
        self.temp_dir.clone().unwrap_or_else(|| {
            #[cfg(unix)]
            {
                let uid = unsafe { libc::geteuid() };
                std::env::temp_dir().join(format!("vtermrs-images-{}", uid))
            }
            #[cfg(not(unix))]
            {
                std::env::temp_dir().join("vtermrs-images")
            }
        })
    }
}

// =============================================================================
// Image Source - Where image data lives
// =============================================================================

/// Represents where image data is stored
#[derive(Debug, Clone, PartialEq)]
pub enum ImageSource {
    /// Small images: data kept in memory
    Inline(Vec<u8>),
    /// Large images: data stored in temp file
    TempFile(PathBuf),
    /// Local file reference (Kitty t=f)
    LocalFile(PathBuf),
    /// Shared memory (Kitty t=s)
    SharedMemory {
        name: String,
        offset: u64,
        size: u64,
    },
    /// Image was rejected due to size limits
    Rejected { reason: String },
}

impl ImageSource {
    /// Get the size of the image data
    pub fn size(&self) -> io::Result<u64> {
        match self {
            Self::Inline(data) => Ok(data.len() as u64),
            Self::TempFile(path) | Self::LocalFile(path) => fs::metadata(path).map(|m| m.len()),
            Self::SharedMemory { size, .. } => Ok(*size),
            Self::Rejected { .. } => Ok(0),
        }
    }

    /// Read the image data (enforcing `ImageLimits::default().max_single_size` before allocating/mmapping, H9)
    pub fn read_data(&self) -> io::Result<Vec<u8>> {
        self.read_data_with_limit(ImageLimits::default().max_image_size)
    }

    pub fn read_data_with_limit(&self, max_bytes: usize) -> io::Result<Vec<u8>> {
        match self {
            Self::Inline(data) => {
                if data.len() > max_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Inline image exceeds max size ({} > {})", data.len(), max_bytes),
                    ));
                }
                Ok(data.clone())
            }
            Self::TempFile(path) | Self::LocalFile(path) => {
                // Open non-blocking on Unix so FIFOs / device nodes never block the thread,
                // then fstat the open fd to reject special files (e.g. /dev/zero) and read
                // with a hard `take(max_bytes + 1)` cap to eliminate TOCTOU / OOM.
                let mut opts = OpenOptions::new();
                opts.read(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
                }
                let file = opts.open(path)?;
                let meta = file.metadata()?;
                if !meta.file_type().is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Image path is not a regular file",
                    ));
                }
                if meta.len() > max_bytes as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Image file exceeds max size ({} > {})",
                            meta.len(),
                            max_bytes
                        ),
                    ));
                }
                let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
                let mut limited = std::io::Read::take(file, (max_bytes as u64).saturating_add(1));
                std::io::Read::read_to_end(&mut limited, &mut buf)?;
                if buf.len() > max_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Image file exceeds max size ({} > {})", buf.len(), max_bytes),
                    ));
                }
                Ok(buf)
            }
            Self::SharedMemory { name, offset, size } => {
                Self::read_shared_memory(name, *offset, *size, max_bytes)
            }
            Self::Rejected { reason } => {
                Err(io::Error::new(io::ErrorKind::InvalidData, reason.clone()))
            }
        }
    }

    /// Read data from POSIX shared memory and unlink it
    #[cfg(unix)]
    fn read_shared_memory(
        name: &str,
        offset: u64,
        size: u64,
        max_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        // Guard against untrusted terminal output opening or unlinking arbitrary
        // POSIX shared memory segments (e.g., audio/browser IPC segments).
        let trimmed = name.strip_prefix('/').unwrap_or(name);
        let valid_shm_name = !trimmed.is_empty()
            && !trimmed.contains('/')
            && !trimmed.contains("..")
            && (trimmed.contains("tty-graphics-protocol") || trimmed.contains("kitty-"));
        if !valid_shm_name {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Refusing to open untrusted POSIX shared memory name",
            ));
        }

        let c_name = std::ffi::CString::new(name)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

        let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }

        let result = (|| {
            let stat = unsafe {
                let mut stat: libc::stat = std::mem::zeroed();
                if libc::fstat(fd, &mut stat) < 0 {
                    return Err(io::Error::last_os_error());
                }
                stat
            };

            let shm_size = stat.st_size as u64;
            let read_size = if size > 0 {
                size.min(shm_size.saturating_sub(offset))
            } else {
                shm_size.saturating_sub(offset)
            };

            if read_size == 0 {
                return Ok(Vec::new());
            }
            if read_size > max_bytes as u64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Shared memory image exceeds max size ({} > {})",
                        read_size, max_bytes
                    ),
                ));
            }

            // Align mmap offset down to OS page boundary (POSIX mmap requires
            // offset to be a multiple of _SC_PAGESIZE or fails with EINVAL).
            let page_size_raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let page_size = if page_size_raw > 0 {
                page_size_raw as u64
            } else {
                4096
            };
            let aligned_offset = offset - (offset % page_size);
            let delta = (offset - aligned_offset) as usize;
            let map_len = (read_size as usize).saturating_add(delta);

            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    fd,
                    aligned_offset as libc::off_t,
                )
            };

            if ptr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }

            let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, map_len) };
            let data = slice[delta..delta + read_size as usize].to_vec();

            unsafe {
                libc::munmap(ptr, map_len);
            }

            Ok(data)
        })();

        unsafe {
            libc::close(fd);
            libc::shm_unlink(c_name.as_ptr());
        }

        result
    }

    #[cfg(not(unix))]
    fn read_shared_memory(
        _name: &str,
        _offset: u64,
        _size: u64,
        _max_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Shared memory not supported on this platform",
        ))
    }

    /// Check if this is a valid image source
    pub fn is_valid(&self) -> bool {
        !matches!(self, Self::Rejected { .. })
    }

    /// Get file path if available (for Elisp to use directly)
    pub fn file_path(&self) -> Option<&PathBuf> {
        match self {
            Self::TempFile(p) | Self::LocalFile(p) => Some(p),
            _ => None,
        }
    }
}

// =============================================================================
// Chunked Image Builder - For streaming large images
// =============================================================================

/// Accumulates chunks for a single image being transmitted
pub struct ChunkedImageBuilder {
    id: u32,
    buffer: Vec<u8>,
    temp_file: Option<PathBuf>,
    total_size: usize,
    limits: ImageLimits,
    rejected: bool,
    reject_reason: Option<String>,
}

impl ChunkedImageBuilder {
    pub fn new(id: u32, limits: ImageLimits) -> Self {
        Self {
            id,
            buffer: Vec::with_capacity(limits.inline_threshold.min(64 * 1024)),
            temp_file: None,
            total_size: 0,
            limits,
            rejected: false,
            reject_reason: None,
        }
    }

    /// Mark this transfer as rejected (e.g. invalid base64 chunk) and clean up any temp file.
    pub fn reject(&mut self, reason: String) {
        if !self.rejected {
            self.rejected = true;
            self.reject_reason = Some(reason);
            self.buffer.clear();
            if let Some(path) = self.temp_file.take() {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Add a chunk of data
    pub fn add_chunk(&mut self, data: &[u8]) -> io::Result<()> {
        if self.rejected {
            return Ok(()); // Silently discard if already rejected
        }

        let new_total = self.total_size + data.len();

        // Check size limit
        if new_total > self.limits.max_image_size {
            self.rejected = true;
            self.reject_reason = Some(format!(
                "Image exceeds maximum size limit ({} > {} bytes)",
                new_total, self.limits.max_image_size
            ));
            // Clean up temp file if exists
            if let Some(ref path) = self.temp_file {
                let _ = fs::remove_file(path);
            }
            self.buffer.clear();
            self.temp_file = None;
            return Ok(());
        }

        self.total_size = new_total;

        // Check if we need to switch to temp file
        if self.temp_file.is_none() && self.total_size > self.limits.inline_threshold {
            if let Err(e) = self.switch_to_temp_file() {
                self.rejected = true;
                self.reject_reason = Some(format!("Failed to create image temp file: {}", e));
                self.buffer.clear();
                return Err(e);
            }
        }

        // Write to appropriate destination
        if let Some(ref path) = self.temp_file {
            let write_res = OpenOptions::new()
                .append(true)
                .open(path)
                .and_then(|mut file| file.write_all(data));
            if let Err(e) = write_res {
                let _ = fs::remove_file(path);
                self.temp_file = None;
                self.rejected = true;
                self.reject_reason = Some(format!("Failed to write image temp file: {}", e));
                return Err(e);
            }
        } else {
            self.buffer.extend_from_slice(data);
        }

        Ok(())
    }

    fn switch_to_temp_file(&mut self) -> io::Result<()> {
        let temp_dir = self.limits.get_temp_dir();
        fs::create_dir_all(&temp_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&temp_dir, fs::Permissions::from_mode(0o700));
        }

        static NEXT_TEMP_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let (path, mut file) = {
            let mut created = None;
            for _ in 0..32 {
                let seq = NEXT_TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let candidate = temp_dir.join(format!(
                    "img-{}-{}-{}-{:x}.tmp",
                    self.id,
                    std::process::id(),
                    seq,
                    nanos
                ));
                let mut opts = fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                match opts.open(&candidate) {
                    Ok(f) => {
                        created = Some((candidate, f));
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            created.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Failed to create unique temp image file",
                )
            })?
        };

        // Write existing buffer to file; remove partial file on write error (M02).
        if let Err(e) = file.write_all(&self.buffer) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        self.buffer.clear();
        self.buffer.shrink_to_fit();

        self.temp_file = Some(path);
        Ok(())
    }

    pub fn finalize(mut self) -> ImageSource {
        if self.rejected {
            return ImageSource::Rejected {
                reason: self
                    .reject_reason
                    .take()
                    .unwrap_or_else(|| "Unknown error".to_string()),
            };
        }

        if let Some(path) = self.temp_file.take() {
            ImageSource::TempFile(path)
        } else {
            ImageSource::Inline(std::mem::take(&mut self.buffer))
        }
    }

    pub fn current_size(&self) -> usize {
        self.total_size
    }

    pub fn is_rejected(&self) -> bool {
        self.rejected
    }
}

impl Drop for ChunkedImageBuilder {
    fn drop(&mut self) {
        // Clean up temp file if builder is dropped without finalizing
        // (e.g., on error or incomplete transmission)
        if let Some(ref path) = self.temp_file {
            let _ = fs::remove_file(path);
        }
    }
}

// =============================================================================
// Image Storage - Manages all stored images
// =============================================================================

/// Metadata for a stored image
#[derive(Debug, Clone)]
pub struct ImageMetadata {
    pub id: u64,
    pub source: ImageSource,
    /// Exact byte size accounted in `ImageStorage::total_size` at registration time.
    pub byte_size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub format: ImageFormat,
    pub created_at: std::time::Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageFormat {
    #[default]
    Unknown,
    Png,
    Jpeg,
    Gif,
    Rgb,
    Rgba,
}

/// Global image storage with FIFO eviction
pub struct ImageStorage {
    images: HashMap<u64, ImageMetadata>,
    insertion_order: Vec<u64>,
    total_size: AtomicU64,
    next_id: AtomicU64,
    limits: ImageLimits,
}

impl ImageStorage {
    pub fn new(limits: ImageLimits) -> Self {
        // Ensure temp directory exists
        let temp_dir = limits.get_temp_dir();
        let _ = fs::create_dir_all(&temp_dir);

        Self {
            images: HashMap::new(),
            insertion_order: Vec::new(),
            total_size: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            limits,
        }
    }

    /// Store an image and return its ID
    pub fn store(
        &mut self,
        source: ImageSource,
        width: Option<u32>,
        height: Option<u32>,
        format: ImageFormat,
    ) -> Option<u64> {
        let cleanup_temp = |src: &ImageSource| {
            if let ImageSource::TempFile(ref path) = src {
                let _ = fs::remove_file(path);
            }
        };

        if !source.is_valid() {
            cleanup_temp(&source);
            return None;
        }

        // Check pixel limit
        if let (Some(w), Some(h)) = (width, height) {
            let pixels = w as u64 * h as u64;
            if pixels > self.limits.max_pixels {
                cleanup_temp(&source);
                return None;
            }
        }

        let size = source.size().unwrap_or(0);

        // Reject oversized images before evicting existing cached entries.
        if size > self.limits.max_image_size as u64
            || size > self.limits.total_storage_limit as u64
        {
            cleanup_temp(&source);
            return None;
        }

        // Evict old images if needed
        self.evict_if_needed(size);

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);

        let metadata = ImageMetadata {
            id,
            source,
            byte_size: size,
            width,
            height,
            format,
            created_at: std::time::Instant::now(),
        };

        self.images.insert(id, metadata);
        self.insertion_order.push(id);
        self.total_size.fetch_add(size, Ordering::SeqCst);

        Some(id)
    }

    /// Get image metadata by ID
    pub fn get(&self, id: u64) -> Option<&ImageMetadata> {
        self.images.get(&id)
    }

    /// Remove an image by ID
    pub fn remove(&mut self, id: u64) -> Option<ImageMetadata> {
        if let Some(metadata) = self.images.remove(&id) {
            self.insertion_order.retain(|&x| x != id);

            self.total_size
                .fetch_sub(metadata.byte_size, Ordering::SeqCst);

            // Clean up temp file
            if let ImageSource::TempFile(ref path) = metadata.source {
                let _ = fs::remove_file(path);
            }

            Some(metadata)
        } else {
            None
        }
    }

    /// Evict oldest images until we have room for new_size bytes and entry count
    fn evict_if_needed(&mut self, new_size: u64) {
        const MAX_IMAGE_STORAGE_ENTRIES: usize = 1024;
        let limit = self.limits.total_storage_limit as u64;

        while self.images.len() >= MAX_IMAGE_STORAGE_ENTRIES
            || self.total_size.load(Ordering::SeqCst) + new_size > limit
        {
            if let Some(&oldest_id) = self.insertion_order.first() {
                self.remove(oldest_id);
            } else {
                break;
            }
        }
    }

    /// Get current total storage used
    pub fn total_size(&self) -> u64 {
        self.total_size.load(Ordering::SeqCst)
    }

    /// Get number of stored images
    pub fn count(&self) -> usize {
        self.images.len()
    }

    /// Clear all images
    pub fn clear(&mut self) {
        for (_, metadata) in self.images.drain() {
            if let ImageSource::TempFile(ref path) = metadata.source {
                let _ = fs::remove_file(path);
            }
        }
        self.insertion_order.clear();
        self.total_size.store(0, Ordering::SeqCst);
    }

    /// Clean up temp directory only if empty so shared or user-configured
    /// directories and other instances' files are never deleted (H03).
    pub fn cleanup_temp_dir(&self) {
        let temp_dir = self.limits.get_temp_dir();
        if temp_dir.exists() {
            let _ = fs::remove_dir(&temp_dir);
        }
    }
}

impl Drop for ImageStorage {
    fn drop(&mut self) {
        self.clear();
        self.cleanup_temp_dir();
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_limits_default() {
        let limits = ImageLimits::default();
        assert_eq!(limits.max_image_size, 50 * 1024 * 1024);
        assert_eq!(limits.inline_threshold, 64 * 1024);
    }

    #[test]
    fn test_image_source_inline() {
        let data = vec![1, 2, 3, 4, 5];
        let source = ImageSource::Inline(data.clone());
        assert!(source.is_valid());
        assert_eq!(source.size().unwrap(), 5);
        assert_eq!(source.read_data().unwrap(), data);
        assert!(source.file_path().is_none());
    }

    #[test]
    fn test_image_source_rejected() {
        let source = ImageSource::Rejected {
            reason: "Too large".to_string(),
        };
        assert!(!source.is_valid());
        assert!(source.read_data().is_err());
    }

    #[test]
    fn test_chunked_builder_small_image() {
        let limits = ImageLimits {
            inline_threshold: 1024,
            ..Default::default()
        };
        let mut builder = ChunkedImageBuilder::new(1, limits);

        builder.add_chunk(b"Hello").unwrap();
        builder.add_chunk(b"World").unwrap();

        let source = builder.finalize();
        match source {
            ImageSource::Inline(data) => {
                assert_eq!(data, b"HelloWorld");
            }
            _ => panic!("Expected inline source"),
        }
    }

    #[test]
    fn test_chunked_builder_large_image_to_file() {
        let limits = ImageLimits {
            inline_threshold: 10, // Very small threshold for testing
            max_image_size: 1000,
            temp_dir: Some(std::env::temp_dir().join("vtermrs-test")),
            ..Default::default()
        };
        let mut builder = ChunkedImageBuilder::new(1, limits);

        // Add data that exceeds inline threshold
        builder.add_chunk(b"12345678901234567890").unwrap();

        let source = builder.finalize();
        match source {
            ImageSource::TempFile(path) => {
                assert!(path.exists());
                let data = fs::read(&path).unwrap();
                assert_eq!(data, b"12345678901234567890");
                // Clean up
                let _ = fs::remove_file(&path);
            }
            _ => panic!("Expected temp file source"),
        }
    }

    #[test]
    fn test_chunked_builder_exceeds_max_size() {
        let limits = ImageLimits {
            max_image_size: 10,
            inline_threshold: 100, // Keep inline to avoid temp file creation
            ..Default::default()
        };
        let mut builder = ChunkedImageBuilder::new(1, limits);

        builder.add_chunk(b"12345").unwrap();
        builder.add_chunk(b"67890").unwrap();
        builder.add_chunk(b"X").unwrap(); // This exceeds the limit

        assert!(builder.is_rejected());

        let source = builder.finalize();
        match source {
            ImageSource::Rejected { reason } => {
                assert!(reason.contains("exceeds maximum size"));
            }
            _ => panic!("Expected rejected source"),
        }
    }

    #[test]
    fn test_image_storage_store_and_get() {
        let limits = ImageLimits::default();
        let mut storage = ImageStorage::new(limits);

        let source = ImageSource::Inline(vec![1, 2, 3]);
        let id = storage.store(source, Some(100), Some(100), ImageFormat::Png);

        assert!(id.is_some());
        let id = id.unwrap();

        let metadata = storage.get(id);
        assert!(metadata.is_some());
        assert_eq!(metadata.unwrap().width, Some(100));
    }

    #[test]
    fn test_image_storage_fifo_eviction() {
        let limits = ImageLimits {
            total_storage_limit: 100,
            ..Default::default()
        };
        let mut storage = ImageStorage::new(limits);

        // Store images that total more than limit
        let id1 = storage.store(
            ImageSource::Inline(vec![0; 40]),
            None,
            None,
            ImageFormat::Unknown,
        );
        let id2 = storage.store(
            ImageSource::Inline(vec![0; 40]),
            None,
            None,
            ImageFormat::Unknown,
        );
        let id3 = storage.store(
            ImageSource::Inline(vec![0; 40]),
            None,
            None,
            ImageFormat::Unknown,
        );

        assert!(id1.is_some());
        assert!(id2.is_some());
        assert!(id3.is_some());

        // First image should have been evicted
        assert!(storage.get(id1.unwrap()).is_none());
        // Later images should still exist
        assert!(storage.get(id2.unwrap()).is_some());
        assert!(storage.get(id3.unwrap()).is_some());
    }

    #[test]
    fn test_image_storage_pixel_limit() {
        let limits = ImageLimits {
            max_pixels: 100,
            ..Default::default()
        };
        let mut storage = ImageStorage::new(limits);

        // This should fail - too many pixels
        let id = storage.store(
            ImageSource::Inline(vec![1, 2, 3]),
            Some(20),
            Some(20), // 400 pixels > 100 limit
            ImageFormat::Png,
        );

        assert!(id.is_none());
    }

    #[test]
    fn test_v0162_image_storage_zero_byte_entry_cap() {
        let mut storage = ImageStorage::new(ImageLimits::default());
        for _ in 0..1200 {
            let _ = storage.store(ImageSource::Inline(Vec::new()), None, None, ImageFormat::Unknown);
        }
        assert!(storage.count() <= 1024);
    }
}
