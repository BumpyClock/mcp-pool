use anyhow::Result;
use serde_json::{Value, json};

use crate::tool_arguments::Output;
pub(crate) use crate::tool_arguments::schema_view::kebab;
use crate::tool_arguments::schema_view::{SchemaView, projection_type};

#[derive(Default)]
struct Content<'a> {
    entries_from: Option<&'a Value>,
    structured_from: Option<&'a Value>,
    json: Vec<Value>,
    text: Vec<String>,
    markdown: Vec<String>,
}

pub struct RenderedResult {
    pub stdout: String,
    pub failed: bool,
}

struct Payload {
    json: Option<Value>,
    is_error: Option<bool>,
    text: Option<String>,
    markdown: Option<String>,
}

pub fn render(result: &Value, output: Output, tool_call: bool) -> Result<RenderedResult> {
    let is_error = explicit_status(result);
    let infer_error = tool_call && is_error.is_none();
    let failed = is_error == Some(true)
        || (result.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && result.get("error").is_some_and(|error| !error.is_null()))
        || (infer_error && has_payload_error(result));
    if output == Output::Raw && (!infer_error || failed) {
        return Ok(RenderedResult {
            stdout: serde_json::to_string_pretty(result)?,
            failed,
        });
    }
    let Payload {
        json,
        is_error,
        text,
        markdown,
    } = payload(result);
    let failed = failed
        || (infer_error
            && is_error.unwrap_or_else(|| json.as_ref().is_some_and(has_payload_error)));
    let text = match output {
        Output::Text => text.or(markdown),
        Output::Markdown => markdown.or(text),
        Output::Auto if json.is_none() => markdown.or(text),
        _ => None,
    };
    let stdout = match text {
        Some(text) => text,
        None if output == Output::Raw => serde_json::to_string_pretty(result)?,
        None => serde_json::to_string_pretty(json.as_ref().unwrap_or(result))?,
    };
    Ok(RenderedResult { stdout, failed })
}

fn payload(result: &Value) -> Payload {
    let mut content = Content::default();
    collect_envelope(result, &mut content, 0);
    if let Some(resources) = result.get("contents").and_then(Value::as_array) {
        for resource in resources {
            collect_resource(resource, &mut content);
        }
    }
    let structured = content
        .structured_from
        .and_then(|envelope| envelope.get("structuredContent"));
    let (markdown, markdown_from) = match structured
        .and_then(|value| value.get("markdown"))
        .and_then(Value::as_str)
    {
        Some(text) => (Some(text.to_owned()), content.structured_from),
        None if !content.markdown.is_empty() => {
            (Some(content.markdown.join("\n")), content.entries_from)
        }
        None => (None, None),
    };
    let (text, text_from) = if let Some(text) = result.as_str() {
        (Some(text.to_owned()), Some(result))
    } else if !content.text.is_empty() {
        (Some(content.text.join("\n")), content.entries_from)
    } else {
        let text = structured
            .and_then(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("text").and_then(Value::as_str))
            })
            .map(str::to_owned);
        let owner = text.as_ref().and(content.structured_from);
        (text, owner)
    };
    let (json, envelope) = if let Some(json) = structured.and_then(structured_json) {
        (Some(json), content.structured_from)
    } else if !content.json.is_empty() {
        let json = if content.json.len() == 1 {
            content.json.pop()
        } else {
            Some(Value::Array(content.json))
        };
        (json, content.entries_from)
    } else {
        [
            (text.as_deref(), text_from),
            (markdown.as_deref(), markdown_from),
        ]
        .into_iter()
        .find_map(|(text, owner)| {
            serde_json::from_str(text?)
                .ok()
                .map(|json| (Some(json), owner))
        })
        .unwrap_or((None, text_from.or(markdown_from)))
    };
    Payload {
        json,
        is_error: envelope.and_then(explicit_status),
        text,
        markdown,
    }
}

fn explicit_status(envelope: &Value) -> Option<bool> {
    envelope.get("isError").and_then(Value::as_bool)
}

fn has_payload_error(payload: &Value) -> bool {
    payload.get("error").is_some_and(|error| match error {
        Value::Null | Value::Bool(false) => false,
        Value::String(message) => !message.trim().is_empty(),
        _ => true,
    })
}

fn structured_json(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => serde_json::from_str(text).ok(),
        Value::Object(_) | Value::Array(_) => Some(unwrap_json(value)),
        _ => None,
    }
}

fn unwrap_json(value: &Value) -> Value {
    if let Some(json) = value.get("json") {
        return json.clone();
    }
    if let Some(object) = value.as_object()
        && object.len() == 1
        && let Some(data) = object.get("data")
    {
        return data.clone();
    }
    value.clone()
}

fn collect_envelope<'a>(result: &'a Value, content: &mut Content<'a>, depth: usize) {
    if content.structured_from.is_none()
        && result
            .get("structuredContent")
            .is_some_and(|value| !value.is_null())
    {
        content.structured_from = Some(result);
    }
    if let Some(entries) = result
        .get("content")
        .and_then(Value::as_array)
        .filter(|_| content.entries_from.is_none())
    {
        content.entries_from = Some(result);
        for entry in entries {
            match entry.get("type").and_then(Value::as_str) {
                Some("resource") => {
                    if let Some(resource) = entry.get("resource") {
                        collect_resource(resource, content);
                    }
                }
                Some("text" | "markdown") => {
                    if let Some(text) = entry.get("text").and_then(Value::as_str) {
                        content.text.push(text.to_owned());
                        if entry.get("type").and_then(Value::as_str) == Some("markdown") {
                            content.markdown.push(text.to_owned());
                        }
                        if let Ok(parsed) = serde_json::from_str(text) {
                            content.json.push(parsed);
                        }
                    }
                }
                Some("json") => {
                    if entry.get("json").is_some() || entry.get("data").is_some() {
                        content.json.push(unwrap_json(entry));
                    }
                }
                _ => {
                    if let Some(text) = entry.as_str()
                        && let Ok(parsed) = serde_json::from_str(text)
                    {
                        content.json.push(parsed);
                    }
                }
            }
        }
    }
    if depth < 2 {
        for key in ["raw", "result"] {
            if let Some(nested) = result.get(key) {
                collect_envelope(nested, content, depth + 1);
            }
        }
    }
}

fn collect_resource(resource: &Value, content: &mut Content) {
    if let Some(text) = resource.get("text").and_then(Value::as_str) {
        content.text.push(text.to_owned());
        if resource
            .get("mimeType")
            .and_then(Value::as_str)
            .is_some_and(|mime| mime.to_lowercase().contains("markdown"))
        {
            content.markdown.push(text.to_owned());
        }
        if let Ok(parsed) = serde_json::from_str(text) {
            content.json.push(parsed);
        }
    } else if resource.get("blob").and_then(Value::as_str).is_some() {
        let uri = resource.get("uri").and_then(Value::as_str).unwrap_or("");
        content.text.push(format!("[Binary resource: {uri}]"));
    }
}

pub fn options(tool: &Value) -> Vec<Value> {
    let Some(schema) = tool.get("inputSchema") else {
        return Vec::new();
    };
    let view = SchemaView::new(schema);
    view.properties()
        .map(|(property, descriptor)| {
            let kind = projection_type(descriptor.get("type"));
            let cli_name = kebab(property);
            let enum_values: Vec<&str> = descriptor
                .get("enum")
                .or_else(|| {
                    if kind == "array" {
                        descriptor.get("items").and_then(|items| items.get("enum"))
                    } else {
                        None
                    }
                })
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let placeholder = if !enum_values.is_empty() {
                format!(
                    "<{cli_name}:{}{}>",
                    enum_values.join("|"),
                    if kind == "array" { ",..." } else { "" }
                )
            } else {
                match kind {
                    "number" => format!("<{cli_name}:number>"),
                    "boolean" => format!("<{cli_name}:true|false>"),
                    "array" => format!("<{cli_name}:value1,value2>"),
                    "object" => format!("<{cli_name}:json>"),
                    _ => descriptor
                        .get("format")
                        .and_then(Value::as_str)
                        .map_or_else(
                            || format!("<{cli_name}>"),
                            |format| format!("<{cli_name}:{format}>"),
                        ),
                }
            };
            let mut option = json!({
                "property":property, "cliName":cli_name, "required":view.required(property),
                "type":kind, "placeholder":placeholder,
            });
            if let Some(object) = option.as_object_mut() {
                for (source, target) in
                    [("description", "description"), ("default", "defaultValue")]
                {
                    if let Some(value) = descriptor.get(source) {
                        object.insert(target.to_owned(), value.clone());
                    }
                }
                if !enum_values.is_empty() {
                    object.insert("enumValues".to_owned(), json!(enum_values));
                }
                if let Some(format) = descriptor.get("format").and_then(Value::as_str) {
                    let display = match format {
                        "date-time" | "iso-8601" => "ISO 8601".to_owned(),
                        "uuid" => "UUID".to_owned(),
                        _ => format
                            .split(['_', '-'])
                            .map(|word| {
                                let mut characters = word.chars();
                                characters.next().map_or_else(String::new, |first| {
                                    first.to_uppercase().collect::<String>() + characters.as_str()
                                })
                            })
                            .collect::<Vec<_>>()
                            .join(" "),
                    };
                    object.insert("formatHint".to_owned(), json!(display));
                }
                let item_kind =
                    projection_type(descriptor.get("items").and_then(|items| items.get("type")));
                if kind == "array" {
                    object.insert("arrayItemType".to_owned(), json!(item_kind));
                    let item_types = descriptor.get("items").and_then(|items| items.get("type"));
                    let strict = item_types.is_some_and(|types| {
                        types.as_str() == Some("boolean")
                            || types.as_array().is_some_and(|types| {
                                !types.is_empty()
                                    && types.iter().all(|kind| kind.as_str() == Some("boolean"))
                            })
                    });
                    object.insert("strictBooleanArray".to_owned(), json!(strict));
                }
                let example = enum_values
                    .first()
                    .map(|value| (*value).to_owned())
                    .or_else(|| {
                        descriptor.get("default").map(|value| {
                            value
                                .as_str()
                                .map_or_else(|| value.to_string(), str::to_owned)
                        })
                    })
                    .or_else(|| match kind {
                        "number" => Some("1".to_owned()),
                        "boolean" => Some("true".to_owned()),
                        "object" => Some(r#"{"key":"value"}"#.to_owned()),
                        "array" => Some(
                            match item_kind {
                                "number" => "1,2",
                                "boolean" => "true,false",
                                "object" => r#"[{"key":"value"}]"#,
                                _ => "value1,value2",
                            }
                            .to_owned(),
                        ),
                        _ if property.to_ascii_lowercase().contains("path") => {
                            Some("/path/to/file.md".to_owned())
                        }
                        _ if property.to_ascii_lowercase().contains("id") => {
                            Some("example-id".to_owned())
                        }
                        _ => None,
                    });
                if let Some(example) = example {
                    object.insert("exampleValue".to_owned(), json!(example));
                }
            }
            option
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    fn render(result: &Value, output: Output) -> Result<String> {
        Ok(super::render(result, output, true)?.stdout)
    }

    #[test]
    fn output_contract_extracts_structured_and_text_content() -> Result<()> {
        let result = json!({"content":[{"type":"text","text":"human"}],"structuredContent":{"data":{"answer":42}}});
        assert_eq!(
            serde_json::from_str::<Value>(&render(&result, Output::Json)?)?,
            json!({"answer":42})
        );
        assert_eq!(render(&result, Output::Text)?, "human");
        assert_eq!(
            serde_json::from_str::<Value>(&render(&result, Output::Raw)?)?,
            result
        );
        let result = json!({"content":[{"type":"text","text":"{\"answer\":42}"}]});
        assert_eq!(
            serde_json::from_str::<Value>(&render(&result, Output::Auto)?)?,
            json!({"answer":42})
        );
        assert_eq!(
            render(
                &json!({"contents":[{"uri":"test://a","mimeType":"text/markdown","text":"# Header"}]}),
                Output::Markdown
            )?,
            "# Header"
        );
        assert_eq!(
            render(&json!("{\"answer\":42}"), Output::Json)?,
            "{\n  \"answer\": 42\n}"
        );
        assert_eq!(
            render(
                &json!({"raw":{"content":[{"type":"text","text":"nested"}]},"structuredContent":"plain"}),
                Output::Text
            )?,
            "nested"
        );
        assert_eq!(
            render(&json!({"structuredContent":"plain"}), Output::Auto)?,
            "plain"
        );
        let markdown = json!({"structuredContent":{"markdown":"# fallback"}});
        assert_eq!(render(&markdown, Output::Text)?, "# fallback");
        let text = json!({"content":[{"type":"text","text":"fallback"}]});
        assert_eq!(render(&text, Output::Markdown)?, "fallback");
        Ok(())
    }

    #[test]
    fn json_items_keep_order_precedence_and_borrowed_result() -> Result<()> {
        let result = json!({"raw":{"result":{"content":[
            {"type":"json","json":{"first":1}},
            {"type":"text","text":"human"},
            {"type":"text","text":"[2,3]"},
            {"type":"json","json":null},
            {"type":"markdown","text":"# heading"}
        ]}}});
        let original = result.clone();
        for output in [Output::Auto, Output::Json] {
            assert_eq!(
                serde_json::from_str::<Value>(&render(&result, output)?)?,
                json!([{"first":1}, [2,3], null])
            );
        }
        assert_eq!(render(&result, Output::Text)?, "human\n[2,3]\n# heading");
        assert_eq!(render(&result, Output::Markdown)?, "# heading");
        assert_eq!(
            serde_json::from_str::<Value>(&render(&result, Output::Raw)?)?,
            original
        );
        assert_eq!(result, original);

        let mut structured = result;
        structured.as_object_mut().context("result object")?.insert(
            "structuredContent".to_owned(),
            json!({"json":{"priority":true}}),
        );
        let original = structured.clone();
        assert_eq!(
            serde_json::from_str::<Value>(&render(&structured, Output::Json)?)?,
            json!({"priority":true})
        );
        assert_eq!(
            render(&structured, Output::Text)?,
            "human\n[2,3]\n# heading"
        );
        assert_eq!(structured, original);
        assert_eq!(
            serde_json::from_str::<Value>(&render(
                &json!({"content":[{"type":"json","json":null}]}),
                Output::Json
            )?)?,
            Value::Null
        );
        Ok(())
    }

    #[test]
    fn errors_are_not_success_shaped() -> Result<()> {
        let result = json!({"isError":true,"content":[{"type":"text","text":"broken"}]});
        assert!(super::render(&result, Output::Json, true)?.failed);
        assert_eq!(render(&result, Output::Text)?, "broken");
        assert_eq!(
            serde_json::from_str::<Value>(&render(&result, Output::Json)?)?,
            result
        );
        let rpc_error = json!({"jsonrpc":"2.0","error":{"code":-32603,"message":"broken"}});
        assert!(super::render(&rpc_error, Output::Json, true)?.failed);
        let payload = json!({"error":"a normal application payload"});
        assert!(!super::render(&payload, Output::Json, false)?.failed);
        Ok(())
    }

    #[test]
    fn machine_options_match_reference_descriptor_shape() {
        let metadata = options(
            &json!({"name":"search","inputSchema":{"type":"object","required":["count"],
                "properties":{"count":{"type":"integer"},"tags":{"type":["array","null"],"items":{"type":"string","enum":["fast","slow"]}}}
            }}),
        );
        assert_eq!(
            metadata,
            vec![
                json!({"property":"count","cliName":"count","required":true,"type":"number","placeholder":"<count:number>","exampleValue":"1"}),
                json!({"property":"tags","cliName":"tags","required":false,"type":"array","placeholder":"<tags:fast|slow,...>",
                "enumValues":["fast","slow"],"arrayItemType":"string","strictBooleanArray":false,"exampleValue":"fast"}),
            ]
        );
        assert_eq!(kebab("Page__Size"), "page-size");
    }
}
