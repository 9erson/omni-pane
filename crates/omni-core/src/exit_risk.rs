//! What closing a window or quitting the app would cost, and the words both
//! confirmations use for it.

/// Closing a window and quitting judge their tabs into this one type, so
/// neither can protect something the other forgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExitRisk {
    /// Unsaved text or imports, which come back at the next launch.
    pub recovered: bool,
    /// Unsaved viewer edits, which nothing brings back.
    pub discarded: bool,
    /// A terminal is running something.
    pub running: bool,
}

impl ExitRisk {
    pub fn any(self) -> bool {
        self.recovered || self.discarded || self.running
    }

    pub fn merge(self, other: Self) -> Self {
        Self {
            recovered: self.recovered || other.recovered,
            discarded: self.discarded || other.discarded,
            running: self.running || other.running,
        }
    }

    /// One sentence per thing at stake; empty when nothing is.
    pub fn detail(self) -> String {
        let mut sentences = Vec::new();
        if self.recovered {
            sentences.push("Unsaved text and imports will be recovered at next launch.");
        }
        if self.discarded {
            sentences.push(
                "Unsaved DOCX, spreadsheet, audio, image, PDF, or 3D edits will be lost unless you save them.",
            );
        }
        if self.running {
            sentences.push("Running terminals will stop.");
        }
        sentences.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_names_only_what_is_at_stake() {
        assert!(!ExitRisk::default().any());
        assert_eq!(ExitRisk::default().detail(), "");
        let edits = ExitRisk {
            discarded: true,
            ..Default::default()
        };
        assert!(edits.any());
        assert!(
            edits
                .detail()
                .contains("PDF, or 3D edits will be lost unless you save")
        );
        assert!(!edits.detail().contains("recovered"));
        let both = edits.merge(ExitRisk {
            running: true,
            ..Default::default()
        });
        assert!(both.detail().ends_with("Running terminals will stop."));
    }
}
