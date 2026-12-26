//! Messages exchanged with the server. `protocol/samples.json` is tested on both sides.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRoom {
    pub room: String,
    pub join_key: String,
    pub host_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ClientMessage {
    Hello {
        v: u32,
        room: String,
        join_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_key: Option<String>,
        profile: String,
    },
    Ping {
        t: f64,
    },
    Profile {
        profile: String,
    },
    Playback(Playback),
    Status {
        state: Status,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Playback {
    pub playing: bool,
    /// Position in the file, in ms, at server time `at`.
    pub position: f64,
    pub rate: f64,
    pub at: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Waiting,
    Synced,
    Adjusting,
    Away,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub id: u64,
    pub host: bool,
    pub profile: String,
    pub state: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    InvalidMessage,
    InvalidInvite,
    RoomFull,
    TooFast,
    Replaced,
    Busy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ServerMessage {
    Welcome { #[serde(rename = "self")] me: u64, now: f64, members: Vec<Member>, playback: Option<Playback> },
    Member { member: Member },
    Left { id: u64 },
    Pong { t: f64, now: f64 },
    Error { code: ErrorCode },
    Playback(Playback),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_samples_round_trip() {
        #[derive(Deserialize)]
        struct Samples {
            client: Vec<serde_json::Value>,
            server: Vec<serde_json::Value>,
        }
        // Integers and floats differ in serde_json, so compare after parsing again.
        let samples: Samples = serde_json::from_str(include_str!("../../../protocol/samples.json")).unwrap();
        for sample in samples.client {
            let message: ClientMessage = serde_json::from_value(sample.clone()).unwrap();
            let written = serde_json::to_value(&message).unwrap();
            let names = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();
            assert_eq!(names(&written), names(&sample));
            assert_eq!(serde_json::from_value::<ClientMessage>(written).unwrap(), message);
        }
        for sample in samples.server {
            serde_json::from_value::<ServerMessage>(sample).unwrap();
        }
    }
}
