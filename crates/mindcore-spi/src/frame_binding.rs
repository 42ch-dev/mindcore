//! Frame-only data transfer objects. No transport or provider capability lives here.

use crate::frame::{CompletenessFlags, FrameProcedure, MindFrame, ProjectionWatermark, Watermark};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
#[serde(remote = "Watermark")]
struct WatermarkDto {
    memory_snapshot: Vec<(String, u64)>,
    memory_vectors: Vec<(String, Option<String>)>,
    grant_snapshot: String,
    knowledge_rev: u64,
    projection: Vec<ProjectionWatermark>,
    document_heads: Vec<(String, String)>,
    now: DateTime<Utc>,
}

impl Serialize for Watermark {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WatermarkDto::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for Watermark {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        WatermarkDto::deserialize(deserializer)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "MindFrame")]
struct MindFrameDto {
    m0: String,
    m1: Vec<FrameRule>,
    /// Absent in a Phase 1A frame; read as an empty procedure part.
    #[serde(default)]
    m1_proc: Vec<FrameProcedure>,
    m2: Vec<FrameItem>,
    m_delta: String,
    mod_hints: Vec<String>,
    completeness_flags: CompletenessFlags,
    watermark: Watermark,
    host_ext_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cognition: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fact_knowledge: Vec<FrameItem>,
}

impl Serialize for MindFrame {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        MindFrameDto::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for MindFrame {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        MindFrameDto::deserialize(deserializer)
    }
}

/// Host-owned extension values, ordered by key.
pub type HostExt = BTreeMap<String, Value>;

/// An admitted evidence item and its source-specific provenance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum FrameItem {
    Knowledge {
        collection: String,
        entry_id: String,
        section_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote_span: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<u64>,
    },
    Memory {
        record_id: String,
        body: Value,
        version: u64,
        anchor: Value,
    },
}

/// A hard rule loaded whole by the narrow reader.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameRule {
    pub collection: String,
    pub entry_id: String,
    pub section_id: Option<String>,
    pub kind: String,
    pub body: Value,
}
