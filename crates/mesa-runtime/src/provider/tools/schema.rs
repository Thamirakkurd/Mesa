//! Tool contracts and the per-dialect JSON schemas offered to a provider.

use super::*;

/// Read-only builtin contracts in schema order (always offered).
pub(super) fn read_only_contracts() -> [ToolContract; 5] {
    [
        ToolContract {
            name: "list_dir",
            description: "List entries of a directory inside the project workspace.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative directory (default: project root).",
                    }
                },
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "read_file",
            description: "Read a UTF-8 text file inside the project workspace.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative file path.",
                    },
                    "start_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional 1-based first line to include.",
                    },
                    "end_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional 1-based last line to include.",
                    }
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "grep_search",
            description: "Recursively search workspace text for a fixed string.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Fixed (non-regex) search string.",
                    },
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative path (default: project root).",
                    }
                },
                "required": ["pattern"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: video_tool::NAME,
            description: video_tool::DESCRIPTION,
            parameters: video_tool::parameters(),
        },
        ToolContract {
            name: STEPS_TOOL,
            description: "Show the user what you work on, as a short list in the order you will do it. Call it at the start of any work with several steps, when a step is done, and when the list changes. Always send the whole list.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "step": {
                                    "type": "string",
                                    "description": "A few plain words, such as \"Run the login test\".",
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"],
                                },
                            },
                            "required": ["step", "status"],
                            "additionalProperties": false,
                        },
                    },
                },
                "required": ["steps"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// Mutating builtin contracts in schema order (offered only when writable).
pub(super) fn mutating_contracts() -> [ToolContract; 3] {
    [
        ToolContract {
            name: "write_file",
            description: "Write a text file inside the project workspace, creating parents.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative file path.",
                    },
                    "content": {
                        "type": "string",
                        "description": "Complete new file content.",
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "edit_file",
            description: "Replace old_string with new_string in a workspace text file.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative file path.",
                    },
                    "old_string": {
                        "type": "string",
                        "description": "Exact text to replace.",
                    },
                    "new_string": {
                        "type": "string",
                        "description": "Replacement text.",
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "Replace every occurrence instead of the first.",
                    }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false,
            }),
        },
        ToolContract {
            name: "run_command",
            description: "Run a shell command in the project root inside the guest. It is \
                          stopped after 60 seconds, unless you give it more.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command run from the project root.",
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 900,
                        "description": "How long it may take, for builds, installs and downloads.",
                    }
                },
                "required": ["command"],
                "additionalProperties": false,
            }),
        },
    ]
}

/// What is left of the builtins for [`ToolSet::files_only`].
const FILE_TOOLS: [&str; 5] = [
    "list_dir",
    "read_file",
    "grep_search",
    "write_file",
    "edit_file",
];

/// Every `(name, description, schema)` pair a set offers, builtins first.
///
/// Mutating builtins appear only when `set.read_only` is false; enabled MCP
/// tools follow sorted by name so the prompt prefix stays deterministic.
pub(super) fn offered_tools(set: &ToolSet) -> Vec<(String, String, Value)> {
    let mut contracts: Vec<ToolContract> = read_only_contracts().into_iter().collect();
    if !set.read_only {
        contracts.extend(mutating_contracts());
    }
    if set.files_only {
        contracts.retain(|tool| FILE_TOOLS.contains(&tool.name));
    }
    if set.only_desk {
        contracts.clear();
    }
    if set.desk.is_some() {
        contracts.extend(own_tasks::tools().map(|tool| ToolContract {
            name: tool.name,
            description: tool.description,
            parameters: tool.parameters,
        }));
    }
    let mut out: Vec<(String, String, Value)> = contracts
        .into_iter()
        .map(|contract| {
            (
                contract.name.to_owned(),
                contract.description.to_owned(),
                contract.parameters,
            )
        })
        .collect();
    // Deterministic prefix for prompt caching: builtins first (contract
    // order above), then MCP tools sorted by name on every request.
    // A read-only turn never even sees a mutating Pilot tool, so the model
    // cannot be talked into calling one.
    let mut mcp = set.mcp.clone();
    if set.read_only {
        mcp.retain(|tool| !is_mutating_pilot_tool(tool));
    }
    mcp.sort_by(|left, right| left.name.cmp(&right.name));
    for tool in &mcp {
        out.push((
            tool.name.clone(),
            tool.description.clone(),
            tool.input_schema.clone(),
        ));
    }
    out
}

/// Shape `set`'s tools for one provider dialect.
///
/// Anthropic uses bare `{name, description, input_schema}` entries, OpenAI
/// wraps each in `{type: "function", function: {...}}`, and Gemini nests
/// declarations under one `function_declarations` object.
pub fn tool_schemas(set: &ToolSet, dialect: Dialect) -> Value {
    let tools = offered_tools(set);
    match dialect {
        Dialect::Anthropic => Value::Array(
            tools
                .into_iter()
                .map(|(name, description, schema)| {
                    json!({
                        "name": name,
                        "description": description,
                        "input_schema": schema,
                    })
                })
                .collect(),
        ),
        Dialect::OpenAi => Value::Array(
            tools
                .into_iter()
                .map(|(name, description, schema)| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": name,
                            "description": description,
                            "parameters": schema,
                        },
                    })
                })
                .collect(),
        ),
        Dialect::Gemini => {
            let declarations: Vec<Value> = tools
                .into_iter()
                .map(|(name, description, schema)| {
                    json!({
                        "name": name,
                        "description": description,
                        "parameters": gemini_schema(&schema),
                    })
                })
                .collect();
            json!([{ "function_declarations": declarations }])
        }
    }
}

/// Uppercase JSON-Schema `type` values for Gemini's OpenAPI subset.
///
/// Gemini's OpenAPI 3.0 schema subset rejects union type arrays
/// (`"type": ["string", "null"]`), which JSON Schema allows and real MCP /
/// tool schemas commonly emit: the model call then fails server-side with
/// a 400. Collapse a multi-kind union to its first non-`null` kind (a
/// nullable single type reads as that type to the model), and uppercase
/// the scalar form as before.
pub(super) fn gemini_schema(schema: &Value) -> Value {
    gemini_schema_inner(schema, false)
}

/// `in_properties`: `true` while walking the values of a `properties` map,
/// where the keys are property names rather than schema keywords, so a
/// property literally named `additionalProperties` must survive.
fn gemini_schema_inner(schema: &Value, in_properties: bool) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, value) in map {
                // Gemini's parameters schema rejects `additionalProperties`,
                // but only as a schema keyword.
                if key == "additionalProperties" && !in_properties {
                    continue;
                }
                let converted = if key == "type" && !in_properties {
                    gemini_type_value(value)
                } else {
                    gemini_schema_inner(value, key == "properties")
                };
                out.insert(key.clone(), converted);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| gemini_schema_inner(item, in_properties))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Convert one JSON-Schema `type` value (scalar or union array) to the
/// scalar Gemini accepts: every kind uppercased, `null` dropped when a
/// concrete kind remains, multiple concrete kinds collapsed to the first.
fn gemini_type_value(value: &Value) -> Value {
    match value {
        Value::String(kind) => Value::String(kind.to_ascii_uppercase()),
        Value::Array(kinds) => {
            let first_concrete = kinds.iter().find_map(|kind| match kind {
                Value::String(kind) if !kind.eq_ignore_ascii_case("null") => {
                    Some(kind.to_ascii_uppercase())
                }
                _ => None,
            });
            match first_concrete {
                Some(kind) => Value::String(kind),
                None => match kinds.first() {
                    // All-null union: keep the original (still uppercased)
                    // single kind rather than inventing a type.
                    Some(Value::String(kind)) => Value::String(kind.to_ascii_uppercase()),
                    other => other.cloned().unwrap_or(Value::Null),
                },
            }
        }
        other => other.clone(),
    }
}

/// Whether `tool` is a state-changing Pilot tool (by server id or, as a
/// fallback, by name when a server re-exports Pilot's tool names).
pub fn is_mutating_pilot_tool(tool: &McpToolDef) -> bool {
    let pilot_server = tool.server_id.contains("mesa-pilot");
    pilot_server && !crate::pilot::mcp::is_read_only_tool(&tool.name)
}
