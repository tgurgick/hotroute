//! Per-session routing state, held by hotroute rather than by an engine's own
//! process memory. Local mode keeps one small file per session; org mode will
//! put the same record in an external store.

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub session_id: String,
    pub started_at: String,
    /// Turns seen so far.
    pub seq: u64,
    /// The route whose engine wrote `engine_state`; state is not carried
    /// across a change of route.
    pub route: Option<String>,
    /// Opaque to hotroute; handed back to the engine on the next turn.
    pub engine_state: Option<Value>,
    /// The session's previous turn, which signals from this turn refer to.
    #[serde(default)]
    pub last_turn_id: Option<String>,
    /// The model this session is on for each route it has used.
    #[serde(default)]
    pub pins: std::collections::BTreeMap<String, Held>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Held {
    pub model: String,
    /// The session turn on which this model was first chosen.
    pub since_seq: u64,
    /// When this route last sent a turn; the provider cache is warm for a
    /// while after it.
    pub last_ts: String,
}

pub trait StateStore: Send + Sync {
    fn get(&self, session_id: &str) -> Result<Option<SessionState>>;
    fn put(&self, state: &SessionState) -> Result<()>;
}

pub struct FileStateStore {
    dir: PathBuf,
}

impl FileStateStore {
    pub fn new(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self, session_id: &str) -> PathBuf {
        // Session ids come from request headers; never use them as file names.
        let name = hex::encode(&Sha256::digest(session_id.as_bytes())[..16]);
        self.dir.join(format!("{name}.json"))
    }
}

impl StateStore for FileStateStore {
    fn get(&self, session_id: &str) -> Result<Option<SessionState>> {
        match std::fs::read(self.path(session_id)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn put(&self, state: &SessionState) -> Result<()> {
        let path = self.path(&state.session_id);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(state)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}
