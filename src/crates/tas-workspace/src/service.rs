//! Implementation of Workspace.
use crate::*;
use std::collections::HashSet;

pub(crate) struct Service;

pub(crate) fn file_kind(_path: &str) -> FileKind {
    todo!()
}

#[allow(clippy::unused_self)]
impl Service {
    pub(crate) fn open(_root: &Path) -> anyhow::Result<Self> {
        todo!()
    }
    pub(crate) fn root(&self) -> &Path {
        todo!()
    }
    pub(crate) fn mode(&self) -> Mode {
        todo!()
    }
    pub(crate) fn take_events(&mut self) -> Option<Receiver<Event>> {
        todo!()
    }
    pub(crate) fn tree(&self, _e: &HashSet<String>) -> Vec<TreeEntry> {
        todo!()
    }
    pub(crate) fn read(&self, _p: &str) -> anyhow::Result<String> {
        todo!()
    }
    pub(crate) fn save(&self, _p: &str, _c: &str) -> anyhow::Result<()> {
        todo!()
    }
    pub(crate) fn create_note(&self, _n: &str) -> anyhow::Result<String> {
        todo!()
    }
    pub(crate) fn config(&self) -> Config {
        todo!()
    }
    pub(crate) fn set_config(&self, _c: Config) -> anyhow::Result<()> {
        todo!()
    }
    pub(crate) fn quick_open(&self, _q: &str, _l: usize) -> Vec<String> {
        todo!()
    }
    pub(crate) fn with_index<T: Default>(
        &self,
        _f: impl FnOnce(&tas_index::Index) -> anyhow::Result<T>,
    ) -> T {
        todo!()
    }
    pub(crate) fn sync_now(&self, _c: Credentials, _p: String) {
        todo!()
    }
    pub(crate) fn open_external(&self, _p: &str, _l: u32) -> anyhow::Result<()> {
        todo!()
    }
}
