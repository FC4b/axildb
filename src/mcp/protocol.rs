//! MCP protocol types — JSON-RPC 2.0 message structures and MCP-specific types.

use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ─── JSON-RPC 2.0 ──────────────────────────────────────────────────────────

/// A JSON-RPC 2.0 request.
#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

/// A JSON-RPC 2.0 response.
#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    /// JSON-RPC 2.0 requires `id: null` for error responses, so always serialize.
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// A JSON-RPC 2.0 error object.
#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

// Standard JSON-RPC error codes.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

impl JsonRpcResponse {
    /// Build a success response.
    pub fn success(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Build an error response.
    pub fn error(id: Option<Value>, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

// ─── MCP types ──────────────────────────────────────────────────────────────

/// MCP server capabilities advertised during initialization.
#[derive(Debug, Serialize)]
pub struct ServerCapabilities {
    pub tools: ToolsCapability,
}

/// Capabilities for the tools feature.
#[derive(Debug, Serialize)]
pub struct ToolsCapability {}

/// MCP server information.
#[derive(Debug, Serialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
}

/// MCP initialize response.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: String,
    pub capabilities: ServerCapabilities,
    pub server_info: ServerInfo,
    /// Optional top-level routing guidance for the client/agent. MCP clients
    /// surface this to the model once at session start, so it steers tool
    /// selection across an overlapping surface (code vs memory vs resume)
    /// without paying per-call description cost. Omitted from the wire when
    /// `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// A tool definition in MCP format.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// MCP tools/list response.
#[derive(Debug, Serialize)]
pub struct ToolsListResult {
    pub tools: Vec<ToolDefinition>,
}

/// A content block in a tool call result: a text, or a picture.
#[derive(Debug)]
pub struct ContentBlock {
    /// `text`, or the kind of a picture, as `image/jpeg`.
    pub content_type: String,
    /// The text, or the picture in base64.
    pub text: String,
}

impl Serialize for ContentBlock {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let is_picture = self.content_type.starts_with("image/");
        let mut block = to.serialize_struct("ContentBlock", if is_picture { 3 } else { 2 })?;
        if is_picture {
            block.serialize_field("type", "image")?;
            block.serialize_field("data", &self.text)?;
            block.serialize_field("mimeType", &self.content_type)?;
        } else {
            block.serialize_field("type", &self.content_type)?;
            block.serialize_field("text", &self.text)?;
        }
        block.end()
    }
}

/// MCP tools/call response.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallResult {
    pub content: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl ToolCallResult {
    /// Build a successful text result.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock {
                content_type: "text".into(),
                text: text.into(),
            }],
            is_error: None,
        }
    }

    /// Build a JSON result (serialized to text).
    pub fn json(value: &Value) -> Self {
        Self::text(serde_json::to_string(value).unwrap_or_else(|_| "{}".into()))
    }

    /// Append a text block after the main content, for notes a client should
    /// show alongside the result without changing the result's own shape.
    pub fn with_note(mut self, text: impl Into<String>) -> Self {
        self.content.push(ContentBlock {
            content_type: "text".into(),
            text: text.into(),
        });
        self
    }

    /// Append a picture of the kind `mime`, as `image/jpeg`.
    pub fn with_picture(mut self, mime: impl Into<String>, bytes: &[u8]) -> Self {
        self.content.push(ContentBlock {
            content_type: mime.into(),
            text: base64(bytes),
        });
        self
    }

    /// Build an error result.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock {
                content_type: "text".into(),
                text: message.into(),
            }],
            is_error: Some(true),
        }
    }
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let bits = (0..3).fold(0u32, |bits, at| {
            bits << 8 | u32::from(three.get(at).copied().unwrap_or(0))
        });
        for at in 0..4 {
            let sign = SIGNS[(bits >> (18 - 6 * at)) as usize & 63];
            out.push(if at <= three.len() { sign as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_picture_is_an_image_block() {
        for (bytes, told) in [
            (&b""[..], ""),
            (b"M", "TQ=="),
            (b"Ma", "TWE="),
            (b"Man", "TWFu"),
            (&[0xFF, 0xD8, 0xFF, 0xE0], "/9j/4A=="),
        ] {
            assert_eq!(base64(bytes), told);
        }
        let result = ToolCallResult::text("a map").with_picture("image/jpeg", b"Man");
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({ "content": [
                { "type": "text", "text": "a map" },
                { "type": "image", "data": "TWFu", "mimeType": "image/jpeg" },
            ]})
        );
    }
}
