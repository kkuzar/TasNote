//! Read queries.
use crate::*;

pub(crate) fn files(_i: &Index) -> anyhow::Result<Vec<String>> {
    todo!()
}
pub(crate) fn backlinks(_i: &Index, _p: &str) -> anyhow::Result<Vec<Location>> {
    todo!()
}
pub(crate) fn resolve_wiki(_i: &Index, _t: &str) -> anyhow::Result<Option<String>> {
    todo!()
}
pub(crate) fn tags(_i: &Index) -> anyhow::Result<Vec<(String, usize)>> {
    todo!()
}
pub(crate) fn tasks(_i: &Index, _d: bool) -> anyhow::Result<Vec<TaskHit>> {
    todo!()
}
pub(crate) fn find_symbols(_i: &Index, _q: &str, _l: usize) -> anyhow::Result<Vec<SymbolHit>> {
    todo!()
}
pub(crate) fn definitions(
    _i: &Index,
    _n: &str,
    _f: Option<&str>,
) -> anyhow::Result<Vec<SymbolHit>> {
    todo!()
}
pub(crate) fn usages(_i: &Index, _n: &str) -> anyhow::Result<Vec<Location>> {
    todo!()
}
pub(crate) fn search(_i: &Index, _t: &str, _l: usize) -> anyhow::Result<Vec<Location>> {
    todo!()
}
pub(crate) fn outline(_i: &Index, _p: &str) -> anyhow::Result<Vec<SymbolHit>> {
    todo!()
}
pub(crate) fn graph(_i: &Index) -> anyhow::Result<Vec<Edge>> {
    todo!()
}
