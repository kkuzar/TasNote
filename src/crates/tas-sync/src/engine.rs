//! Backend access, chunking, manifest and the sync algorithm.
use crate::*;

pub(crate) struct Engine;

impl Engine {
    pub(crate) fn connect(
        _b: &BackendConfig,
        _c: &Credentials,
        _p: &str,
    ) -> Result<Self, SyncError> {
        todo!()
    }
    pub(crate) fn sync(&self, _root: &Path, _o: &SyncOptions) -> Result<SyncReport, SyncError> {
        todo!()
    }
}
