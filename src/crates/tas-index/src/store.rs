//! Schema, scan and per-file update.
use crate::{Index, ScanReport};
use std::path::Path;

pub(crate) fn open(_root: &Path, _db: &Path) -> anyhow::Result<Index> {
    todo!()
}
pub(crate) fn scan(_i: &mut Index) -> anyhow::Result<ScanReport> {
    todo!()
}
pub(crate) fn update_file(_i: &mut Index, _p: &str, _c: &str) -> anyhow::Result<bool> {
    todo!()
}
pub(crate) fn remove_file(_i: &mut Index, _p: &str) -> anyhow::Result<()> {
    todo!()
}
