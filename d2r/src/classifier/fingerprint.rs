//! Tells whether a file's contents actually changed.
//!
//! The game rewrites a save file for reasons that have nothing to do with the player saving. So
//! "the file was written" and "the file changed" are two different questions. Answering the
//! second one needs the file's contents. Reading those is the only place in the classifier that
//! touches the filesystem, which is why it sits behind a trait -- so the rest can be tested
//! without a real filesystem.

use std::fs;
use std::path::Path;
use std::time::Duration;

/// Enough of a file's contents to recognise a change in them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    /// The size in bytes. Compared before the hash, since two fingerprints of different sizes
    /// are already known to differ.
    pub size: u64,

    /// A hash of the whole file.
    pub hash: [u8; 32],
}

/// Somewhere fingerprints come from.
///
/// The classifier decides which files are worth fingerprinting, then asks for them through this
/// trait -- it never opens a file itself. Tests supply their own implementation, so they never
/// touch a real disk.
pub trait Fingerprints {
    /// Fingerprints a file, or reports `None` if it could not be read.
    fn fingerprint(&mut self, path: &Path) -> Option<Fingerprint>;
}

/// How long to wait before a second attempt at reading a save.
const RETRY_DELAY: Duration = Duration::from_millis(25);

/// Reads fingerprints from the real filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileFingerprints;

impl Fingerprints for FileFingerprints {
    /// Reads and hashes the file, retrying once.
    ///
    /// The game may still be writing the file when it is read, so the read can lose that race
    /// and fail. One retry seems enough, with no partial reads seen. If the second try also
    /// fails, the file is treated as "unknown" -- that is safer than blocking the sensing loop
    /// for a file that may well be gone for good.
    fn fingerprint(&mut self, path: &Path) -> Option<Fingerprint> {
        for attempt in 0..2 {
            match fs::read(path) {
                Ok(contents) => {
                    let fingerprint = Fingerprint {
                        size: contents.len() as u64,
                        hash: *blake3::hash(&contents).as_bytes(),
                    };

                    tracing::trace!(
                        path = %path.display(),
                        size = fingerprint.size,
                        attempt,
                        "read the file"
                    );

                    return Some(fingerprint);
                }
                Err(error) => {
                    if attempt == 0 {
                        tracing::trace!(path = %path.display(), %error, "retrying the read");
                        std::thread::sleep(RETRY_DELAY);
                    } else {
                        // This deserves a warning, not just a note: a save that cannot be read
                        // looks the same as one nothing happened to. So an event is silently
                        // lost.
                        tracing::warn!(
                            path = %path.display(),
                            %error,
                            "could not read the file, so any change to it will be missed"
                        );
                    }
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real reader has to survive a file that is not there. By the time a deletion is looked
    /// at, the file is already gone.
    #[test]
    fn reports_nothing_for_a_file_that_does_not_exist() {
        let mut fingerprints = FileFingerprints;
        let missing = Path::new("no-such-directory-8f3a/no-such-file.d2s");

        assert_eq!(fingerprints.fingerprint(missing), None);
    }
}
