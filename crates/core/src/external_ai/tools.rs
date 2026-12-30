//! 本机 MCP 工具。仅保留 6 个便签工具，写入走便签命令。
//!
//! 9 个历史待办工具已从 `tools/list` 移除；旧客户端通过既有授权直接调用时
//! 返回「待办接口已停用」，不读取也不改写历史待办。

use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};

use crate::notes::{Note, NoteCommands, NoteError, NoteInput};

use super::Shared;

pub(super) const TODO_API_RETIRED: &str = "待办接口已停用";

const RETIRED_TODO_TOOLS: &[&str] = &[
    "list_lists",
    "list_todos",
    "get_todo",
    "create_todo",
    "update_todo",
    "complete_todo",
    "uncomplete_todo",
    "delete_todo",
    "restore_todo",
];

const NOTE_FIELDS: &[&str] = &["id", "revision", "title", "body", "tags", "pinned"];

pub(super) fn definitions() -> Value {
    json!([
        tool(
            "list_notes",
            "读取便签。默认不含回收站",
            json!({
                "type": "object",
                "properties": { "includeTrash": { "type": "boolean" } },
                "additionalProperties": false
            })
        ),
        tool(
            "get_note",
            "按 id 读取一篇便签，含正文和修订号。回收站里的也能读到",
            obj_id(false)
        ),
        tool(
            "create_note",
            "新建一篇便签",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "pinned": { "type": "boolean" }
                },
                "additionalProperties": false
            })
        ),
        tool(
            "update_note",
            "按修订号保存便签。冲突时不覆盖",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "revision": { "type": "integer" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "pinned": { "type": "boolean" }
                },
                "required": ["id", "revision"],
                "additionalProperties": false
            })
        ),
        tool("delete_note", "软删除便签，进入回收站", obj_id(true)),
        tool("restore_note", "从回收站恢复便签", obj_id(true)),
    ])
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
    })
}

fn obj_id(revision: bool) -> Value {
    if revision {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "revision": { "type": "integer" }
            },
            "required": ["id", "revision"],
            "additionalProperties": false
        })
    } else {
        json!({
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"],
            "additionalProperties": false
        })
    }
}

pub(super) fn call(shared: &Shared, name: &str, args: &Value) -> Result<Value, String> {
    if !shared.enabled.load(Ordering::Acquire) {
        return Err("未授权".to_owned());
    }
    let args = match args {
        Value::Object(_) => args,
        Value::Null => &Value::Null,
        _ => return Err("参数无效".to_owned()),
    };
    if RETIRED_TODO_TOOLS.contains(&name) {
        return Err(TODO_API_RETIRED.to_owned());
    }
    match name {
        "list_notes" => list_notes(shared, args),
        "get_note" => get_note(shared, args),
        "create_note" => create_note(shared, args),
        "update_note" => update_note(shared, args),
        "delete_note" => note_gate(shared, args, true),
        "restore_note" => note_gate(shared, args, false),
        _ => Err("不在范围内".to_owned()),
    }
}

fn note_message(err: &NoteError) -> String {
    match err {
        NoteError::Store(_) => "写盘失败".to_owned(),
        other => other.to_string(),
    }
}

fn ready(shared: &Shared) -> Result<(), String> {
    if shared.enabled.load(Ordering::Acquire) {
        Ok(())
    } else {
        Err("未授权".to_owned())
    }
}

fn object<'a>(args: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let map = match args {
        Value::Null => return Ok(empty_map()),
        Value::Object(map) => map,
        _ => return Err("参数无效".to_owned()),
    };
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("参数无效".to_owned());
    }
    Ok(map)
}

fn empty_map() -> &'static Map<String, Value> {
    use std::sync::OnceLock;
    static EMPTY: OnceLock<Map<String, Value>> = OnceLock::new();
    EMPTY.get_or_init(Map::new)
}

fn require_id(map: &Map<String, Value>) -> Result<String, String> {
    match map.get("id") {
        Some(Value::String(id)) if !id.is_empty() => Ok(id.clone()),
        _ => Err("参数无效".to_owned()),
    }
}

fn require_revision(map: &Map<String, Value>) -> Result<u64, String> {
    match map.get("revision") {
        Some(Value::Number(number)) => number.as_u64().ok_or_else(|| "参数无效".to_owned()),
        _ => Err("参数无效".to_owned()),
    }
}

fn list_notes(shared: &Shared, args: &Value) -> Result<Value, String> {
    let map = object(args, &["includeTrash"])?;
    let include_trash = optional_bool(map, "includeTrash")?.unwrap_or(false);
    ready(shared)?;
    let notes = notes(shared)?;
    let mut listed = notes.list();
    if include_trash {
        listed.extend(notes.deleted());
    }
    Ok(json!({ "notes": listed.iter().map(note_json).collect::<Vec<_>>() }))
}

fn get_note(shared: &Shared, args: &Value) -> Result<Value, String> {
    let map = object(args, &["id"])?;
    let id = require_id(map)?;
    ready(shared)?;
    let note = notes(shared)?.get(&id).map_err(|err| note_message(&err))?;
    Ok(note_json(&note))
}

fn create_note(shared: &Shared, args: &Value) -> Result<Value, String> {
    let map = object(args, &["title", "body", "tags", "pinned"])?;
    let input = NoteInput {
        title: optional_string(map, "title")?.unwrap_or_default(),
        body: optional_string(map, "body")?.unwrap_or_default(),
        tags: optional_tags(map)?.unwrap_or_default(),
        pinned: optional_bool(map, "pinned")?.unwrap_or(false),
    };
    ready(shared)?;
    let note = notes(shared)?
        .create(&input)
        .map_err(|err| note_message(&err))?;
    Ok(note_json(&note))
}

fn update_note(shared: &Shared, args: &Value) -> Result<Value, String> {
    let map = object(args, NOTE_FIELDS)?;
    let id = require_id(map)?;
    let revision = require_revision(map)?;
    ready(shared)?;
    let notes = notes(shared)?;
    let current = notes.get(&id).map_err(|err| note_message(&err))?;
    if current.is_deleted() {
        return Err(format!("便签已在回收站：{id}"));
    }
    let input = NoteInput {
        title: optional_string(map, "title")?.unwrap_or(current.title),
        body: optional_string(map, "body")?.unwrap_or(current.body),
        tags: optional_tags(map)?.unwrap_or(current.tags),
        pinned: optional_bool(map, "pinned")?.unwrap_or(current.pinned),
    };
    ready(shared)?;
    let note = notes
        .save(&id, revision, &input)
        .map_err(|err| note_message(&err))?;
    Ok(note_json(&note))
}

fn note_gate(shared: &Shared, args: &Value, delete: bool) -> Result<Value, String> {
    let map = object(args, &["id", "revision"])?;
    let id = require_id(map)?;
    let revision = require_revision(map)?;
    ready(shared)?;
    let notes = notes(shared)?;
    let note = if delete {
        notes.soft_delete(&id, revision)
    } else {
        notes.restore(&id, revision)
    }
    .map_err(|err| note_message(&err))?;
    Ok(note_json(&note))
}

fn notes(shared: &Shared) -> Result<&NoteCommands, String> {
    shared.notes.as_ref().ok_or_else(|| "写盘失败".to_owned())
}

fn optional_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err("参数无效".to_owned()),
    }
}

fn optional_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err("参数无效".to_owned()),
    }
}

fn optional_tags(map: &Map<String, Value>) -> Result<Option<Vec<String>>, String> {
    match map.get("tags") {
        None => Ok(None),
        Some(Value::Array(items)) => {
            let mut tags = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(tag) => tags.push(tag.clone()),
                    _ => return Err("参数无效".to_owned()),
                }
            }
            Ok(Some(tags))
        }
        Some(_) => Err("参数无效".to_owned()),
    }
}

fn note_json(note: &Note) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), json!(note.id));
    map.insert("title".to_owned(), json!(note.title));
    map.insert("body".to_owned(), json!(note.body));
    map.insert("tags".to_owned(), json!(note.tags));
    map.insert("pinned".to_owned(), json!(note.pinned));
    map.insert("revision".to_owned(), json!(note.revision));
    map.insert("createdAt".to_owned(), json!(note.created_at.as_millis()));
    map.insert("updatedAt".to_owned(), json!(note.updated_at.as_millis()));
    if let Some(deleted_at) = note.deleted_at {
        map.insert("deletedAt".to_owned(), json!(deleted_at.as_millis()));
    }
    Value::Object(map)
}
