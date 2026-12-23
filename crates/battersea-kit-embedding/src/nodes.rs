//! Copyright (c) Scott A Dixon
//!
//! The kit's handlers, generic over the port they reach the application through.
use crate::{codes, pass, Embedding, Item, Items, Neighbour, Port, SpendEstimate, Stored, Vectors};
use async_trait::async_trait;
use battersea_flow::{
    ports::effective_parameter_value,
    prompt_markdown::{prompt_fragment_text, prompt_fragment_value, PromptFragmentEncoding},
    template_engine::render_port_formatter,
    FlowNode, FlowNodeDefinition,
};
use battersea_kit::text::activation_text;
use battersea_model::{check_embeddings, Failure};
use battersea_runtime::{error_codes, Error, NodeHandler, RegistryBuilder, Retained, Token};
use battersea_work::{AssignmentId, Cost, Staged, SubjectId, Unit};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

/// `embedding.source`: the subjects the activation's `assignment` value leases, each with
/// its text.
pub struct SourceHandler;
/// `embedding.query`: the activation's `query` value as the text to embed.
pub struct QueryHandler;
/// `embedding.embed`: one vector for each text, through the port's embedding adapter.
pub struct EmbedHandler;
/// `embedding.output`: stages each vector against the assignment that leases its subject.
pub struct OutputHandler;
/// `embedding.nearest`: the subjects whose stored vectors lie nearest the query.
pub struct NearestHandler;

/// Installs the kit's handlers on a host that implements [`Port`].
pub fn register_handlers<H: Port>(builder: &mut RegistryBuilder<H>) -> Result<(), String> {
    builder.register(SourceHandler)?;
    builder.register(QueryHandler)?;
    builder.register(EmbedHandler)?;
    builder.register(OutputHandler)?;
    builder.register(NearestHandler)?;
    Ok(())
}

/// `record` as a token of `token_type`.
fn token(token_type: &str, record: &impl Serialize) -> Result<Token, Error> {
    Ok(Token {
        token_type: token_type.into(),
        value: serde_json::to_value(record).map_err(|error| {
            Error::internal(Failure::from("The record cannot be serialised.").caused_by(&error))
        })?,
    })
}

/// The record a token of the kit's type carries.
fn record<T: DeserializeOwned>(token: &Token) -> Result<T, Error> {
    serde_json::from_value(token.value.clone()).map_err(|error| {
        Error::invalid_request(
            error_codes::INCOMPATIBLE_TOKEN_TYPE,
            Failure::from("The token is malformed.")
                .with_context("tokenType", token.token_type.as_str())
                .caused_by(&error),
        )
    })
}

/// `text` as the node's output `port` renders it for the embedding model.
fn render(definition: &FlowNodeDefinition, port: &str, text: &str) -> Result<String, Error> {
    let port = definition
        .output_ports
        .iter()
        .find(|candidate| candidate.name == port)
        .ok_or_else(|| {
            Error::internal(
                Failure::from("The definition declares no such output port.")
                    .with_context("definition", definition.class_name.as_str())
                    .with_context("port", port),
            )
        })?;
    let mut bindings = Map::new();
    bindings.insert("text".into(), json!(text));
    render_port_formatter(port, None, &bindings).map_err(|error| {
        Error::internal(
            Failure::from("Rendering the output port failed.")
                .with_context("definition", definition.class_name.as_str())
                .with_context("port", port.name.as_str())
                .caused_by_text(error.to_string()),
        )
    })
}

/// A refusal with one of the kit's codes.
fn refuse(code: &'static str, failure: impl Into<Failure>) -> Error {
    Error::recoverable(code, failure)
}

#[async_trait]
impl<H: Port> NodeHandler<H> for SourceHandler {
    fn handler_id(&self) -> &'static str {
        "embedding.source"
    }
    async fn execute_node(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        definition: &FlowNodeDefinition,
        values: Option<&HashMap<String, Value>>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let id = AssignmentId::from(activation_text(values, "assignment")?);
        let assignment = host
            .work(runtime)
            .assignment(&id)
            .await
            .map_err(pass::refused)?;
        let scope = H::run_state(runtime).scope.clone();
        if assignment.pass.as_str() != pass::PASS || assignment.scope != scope {
            return Err(refuse(
                codes::UNKNOWN_ASSIGNMENT,
                Failure::from("Assignment is not of the embedding pass in the run's scope.")
                    .with_context("assignment", id.to_string())
                    .with_context("scope", scope.to_string()),
            ));
        }
        let subjects: Vec<SubjectId> = assignment
            .entries
            .iter()
            .filter_map(|entry| match &entry.unit {
                Unit::Subject(subject) => Some(subject.clone()),
                Unit::Scope => None,
            })
            .collect();
        let held = host.items(runtime, &scope, &subjects).await?;
        if held.len() != subjects.len() {
            return Err(Error::internal(
                Failure::from("The port did not return one item for each subject.")
                    .with_context("subjects", subjects.len())
                    .with_context("items", held.len()),
            ));
        }
        let mut items = Vec::with_capacity(held.len());
        for (subject, item) in subjects.into_iter().zip(held) {
            items.push(Item {
                subject: Some(subject),
                text: render(definition, "items", &item.text)?,
                extension: item.extension,
            });
        }
        let items = Items {
            assignment: Some(id),
            items,
        };
        host.emit_flow_token(
            runtime,
            &node.id,
            "items",
            token("embedding.items", &items)?,
            cancel,
        )
        .await
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for QueryHandler {
    fn handler_id(&self) -> &'static str {
        "embedding.query"
    }
    async fn execute_node(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        definition: &FlowNodeDefinition,
        values: Option<&HashMap<String, Value>>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let query = activation_text(values, "query")?;
        let text = render(definition, "text", &query)?;
        let fragment = Token {
            token_type: "prompt.fragment".into(),
            value: prompt_fragment_value(text, PromptFragmentEncoding::PlainText),
        };
        host.emit_flow_token(runtime, &node.id, "text", fragment, cancel)
            .await
    }
}

/// The items a token on the embed node's input carries: the items of an assignment, or the
/// text of a fragment as one item without a subject.
fn items_of<X: DeserializeOwned + Default>(token: &Token) -> Result<Items<X>, Error> {
    if token.token_type == "embedding.items" {
        return record(token);
    }
    let text = prompt_fragment_text(&token.value).ok_or_else(|| {
        Error::invalid_request(
            error_codes::INCOMPATIBLE_TOKEN_TYPE,
            Failure::from("The token carries no text.")
                .with_context("tokenType", token.token_type.as_str()),
        )
    })?;
    Ok(Items {
        assignment: None,
        items: vec![Item {
            subject: None,
            text,
            extension: X::default(),
        }],
    })
}

#[async_trait]
impl<H: Port> NodeHandler<H> for EmbedHandler {
    fn handler_id(&self) -> &'static str {
        "embedding.embed"
    }
    async fn execute_node(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _values: Option<&HashMap<String, Value>>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let Items { assignment, items } =
            items_of::<H::Extension>(&*host.take_flow_input_token(runtime, &node.id, "texts")?)?;
        let embedder = host.embedder(runtime, &node.id)?;
        let model = embedder.model().clone();
        let batch = embedder.batch_limit().unwrap_or(items.len()).max(1);
        let mut embeddings = Vec::with_capacity(items.len());
        for items in items.chunks(batch) {
            if cancel.is_cancelled() {
                return Err(Error::cancelled(
                    error_codes::ACTIVATION_CANCELLED,
                    "Flow activation cancelled.",
                ));
            }
            let texts: Vec<String> = items.iter().map(|item| item.text.clone()).collect();
            let counted = match embedder.count_tokens(&texts).await {
                Ok(usage) => usage.input_tokens.ok_or_else(|| {
                    battersea_model::Failure::from("The embedder counted no tokens.")
                }),
                Err(failure) => Err(failure),
            };
            let estimate = SpendEstimate {
                texts: texts.len() as u64,
                tokens: counted.map_err(|failure| refuse(codes::PROVIDER_FAILED, failure))?,
            };
            let reservation = host.reserve(runtime, &node.id, estimate).await?;
            let embedded = match embedder.embed(&texts).await {
                Ok(embedded) => {
                    check_embeddings(&model, texts.len(), &embedded.vectors).map(|()| embedded)
                }
                Err(failure) => Err(failure),
            };
            let vectors = match embedded {
                Ok(embedded) => {
                    // The call's report settles it. The count stands where the report
                    // states no tokens read.
                    let read = embedded.report.usage.input_tokens;
                    host.settle(runtime, reservation, read.unwrap_or(estimate.tokens))
                        .await?;
                    embedded.vectors
                }
                Err(failure) => {
                    host.settle(runtime, reservation, 0).await?;
                    return Err(refuse(codes::PROVIDER_FAILED, failure));
                }
            };
            embeddings.extend(items.iter().zip(vectors).map(|(item, vector)| Embedding {
                subject: item.subject.clone(),
                vector,
                extension: item.extension.clone(),
            }));
        }
        let vectors = Vectors {
            model,
            assignment,
            embeddings,
        };
        host.emit_flow_token(
            runtime,
            &node.id,
            "vectors",
            token("embedding.vectors", &vectors)?,
            cancel,
        )
        .await
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for OutputHandler {
    fn handler_id(&self) -> &'static str {
        "embedding.output"
    }
    async fn execute_sink(
        &self,
        host: &H,
        runtime: &mut H::State,
        _node: &FlowNode,
        _port: &str,
        value: Retained<Token>,
    ) -> Result<(), Error> {
        let Vectors {
            model,
            assignment,
            embeddings,
        }: Vectors<H::Extension> = record(&value)?;
        let id = assignment
            .ok_or_else(|| refuse(codes::UNKNOWN_ASSIGNMENT, "The vectors name no assignment."))?;
        let work = host.work(runtime);
        let assignment = work.assignment(&id).await.map_err(pass::refused)?;
        let scope = H::run_state(runtime).scope.clone();
        // Every vector is checked before any is staged, so a refusal stages nothing.
        let mut vectors = Vec::with_capacity(embeddings.len());
        for embedding in embeddings {
            let subject = embedding
                .subject
                .ok_or_else(|| refuse(codes::UNKNOWN_SUBJECT, "A vector names no subject."))?;
            let key = pass::entry(&scope, &subject);
            if !assignment.entries.contains(&key) {
                return Err(refuse(
                    codes::UNKNOWN_ASSIGNMENT,
                    Failure::from("Assignment does not lease the subject.")
                        .with_context("assignment", id.to_string())
                        .with_context("subject", subject.to_string()),
                ));
            }
            let stored = Stored {
                subject,
                model: model.clone(),
                vector: embedding.vector,
                extension: embedding.extension,
            };
            vectors.push((key, stored));
        }
        for (key, stored) in vectors {
            let staged = Staged {
                key,
                output: pass::output_digest(&stored.model, &stored.vector),
                cost: Cost::default(),
            };
            work.stage(&id, staged).await.map_err(pass::refused)?;
            host.stage(runtime, stored).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl<H: Port> NodeHandler<H> for NearestHandler {
    fn handler_id(&self) -> &'static str {
        "embedding.nearest"
    }
    async fn execute_node(
        &self,
        host: &H,
        runtime: &mut H::State,
        node: &FlowNode,
        definition: &FlowNodeDefinition,
        _values: Option<&HashMap<String, Value>>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let query: Vectors<H::Extension> =
            record(&*host.take_flow_input_token(runtime, &node.id, "query")?)?;
        let [embedding] = query.embeddings.as_slice() else {
            return Err(refuse(
                codes::INVALID_QUERY,
                Failure::from("A query is one vector.")
                    .with_context("vectors", query.embeddings.len()),
            ));
        };
        let limit = effective_parameter_value(node, definition, "limit")
            .and_then(|value| value.as_u64())
            .unwrap_or(10) as usize;
        let scope = H::run_state(runtime).scope.clone();
        let mut neighbours: Vec<Neighbour<H::Extension>> = host
            .nearest(runtime, &scope, &query.model, &embedding.vector, limit)
            .await?;
        neighbours.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then_with(|| a.subject.cmp(&b.subject))
        });
        neighbours.truncate(limit);
        host.emit_flow_token(
            runtime,
            &node.id,
            "neighbours",
            token("embedding.neighbours", &neighbours)?,
            cancel,
        )
        .await
    }
}
