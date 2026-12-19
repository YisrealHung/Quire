use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticCategory {
    Operator,
    Filter,
    ColorSpace,
    FontSubtype,
    XObjectSubtype,
    Other,
}

impl fmt::Display for DiagnosticCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiagnosticCategory::Operator => write!(f, "Operator"),
            DiagnosticCategory::Filter => write!(f, "Filter"),
            DiagnosticCategory::ColorSpace => write!(f, "ColorSpace"),
            DiagnosticCategory::FontSubtype => write!(f, "FontSubtype"),
            DiagnosticCategory::XObjectSubtype => write!(f, "XObjectSubtype"),
            DiagnosticCategory::Other => write!(f, "Other"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PageDiagnostics {
    pub total_ops: usize,
    pub executed_ops: usize,
    pub unsupported_counts: BTreeMap<(DiagnosticCategory, String), usize>,
    pub warnings: Vec<String>,
}

impl PageDiagnostics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_unsupported(&mut self, category: DiagnosticCategory, name: impl Into<String>) {
        let key = (category, name.into());
        *self.unsupported_counts.entry(key).or_insert(0) += 1;
    }

    pub fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }

    pub fn merge(&mut self, other: &PageDiagnostics) {
        self.total_ops += other.total_ops;
        self.executed_ops += other.executed_ops;
        for (k, v) in &other.unsupported_counts {
            *self.unsupported_counts.entry(k.clone()).or_insert(0) += v;
        }
        self.warnings.extend(other.warnings.iter().cloned());
    }

    /// Returns unsupported items sorted by descending count, then category/name.
    pub fn sorted_unsupported(&self) -> Vec<(&(DiagnosticCategory, String), usize)> {
        let mut items: Vec<_> = self.unsupported_counts.iter().map(|(k, &v)| (k, v)).collect();
        items.sort_by(|(ka, va), (kb, vb)| vb.cmp(va).then_with(|| ka.cmp(kb)));
        items
    }

    pub fn format_summary(&self) -> String {
        let mut out = format!(
            "Ops executed: {}/{}",
            self.executed_ops, self.total_ops
        );
        let unsupported = self.sorted_unsupported();
        if !unsupported.is_empty() {
            out.push_str("\nUnsupported features (sorted by frequency):");
            for ((cat, name), count) in unsupported {
                out.push_str(&format!("\n  - [{cat}] {name}: {count}"));
            }
        }
        if !self.warnings.is_empty() {
            out.push_str("\nWarnings:");
            for w in &self.warnings {
                out.push_str(&format!("\n  ! {w}"));
            }
        }
        out
    }
}
