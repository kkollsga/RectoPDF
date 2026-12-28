//! Words for what happened to the record as a whole, shown until the reader has moved on. A record keeps only the code.

pub const DAMAGED: &str = "record_damaged";
pub const NEWER: &str = "record_newer";
pub const NEWER_KEPT: &str = "record_newer_kept";
pub const OTHER_INSTANCE: &str = "other_instance";
pub const UNREADABLE: &str = "record_unreadable";
pub const OLDER_RECORD: &str = "record_older";
/// An unfinished removal (`recto_control::removal_store::gate::Withheld::code`, which these two are).
pub const REMOVAL_PENDING: &str = "removal_pending";
pub const REMOVAL_UNREADABLE: &str = "removal_unreadable";

/// The words for a code. `None` for one this build doesn't know, which is all a forged one can come to.
pub fn words(code: &str) -> Option<&'static str> {
    Some(match code {
        DAMAGED => {
            "Your last session's state couldn't be read. Any unsaved edits that could be found have been brought back, and the damaged state has been kept in the state folder. None of your PDFs were touched."
        }
        NEWER => "Your last session was saved by a newer version of RectoPDF, so it's been left as it is, ready for that version. RectoPDF started empty.",
        NEWER_KEPT => "Your last session was saved by a newer version of RectoPDF, so it's been left as it is. This is your session from before that update.",
        OTHER_INSTANCE => "Another RectoPDF is keeping your session's state, so what you do in this window won't be remembered.",
        OLDER_RECORD => {
            "The latest save of your session's state couldn't be read, so this is the one before it, and the last moments before you closed may be missing. Any unsaved edits are still here, as those are kept apart."
        }
        UNREADABLE => {
            "Your last session's state couldn't be read just now, so it's been left as it is, and what you do in this window won't be remembered. Quit and open RectoPDF again to try again."
        }
        REMOVAL_PENDING => {
            "RectoPDF stopped part way through removing data from a document. So that nothing it was removing comes back, your last session has been left exactly as it is and wasn't reopened, and what you do in this window won't be remembered."
        }
        REMOVAL_UNREADABLE => {
            "RectoPDF found an unfinished removal it can't read (it may be damaged, from a newer RectoPDF, or on a disk it can't write to). So that nothing it was removing comes back, your last session has been left exactly as it is and wasn't reopened, and what you do in this window won't be remembered."
        }
        _ => return None,
    })
}

/// When writing it out has failed. Never kept, so it needs no code.
pub const SAVE_FAILED: &str = "RectoPDF couldn't save its state, so what's changed since the last save would be lost if it closed now.";
