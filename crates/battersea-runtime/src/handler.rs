use crate::{ExecutionHost, Retained, Token};
use async_trait::async_trait;
use battersea_flow::{FlowNode, FlowNodeDefinition};
use serde_json::Value;
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

// async_trait adds must_use to boxed futures; dispatch arguments retain the port contract.
#[allow(clippy::double_must_use, clippy::too_many_arguments)]
#[async_trait]
pub trait NodeHandler<H: ExecutionHost>: Send + Sync {
    /// Returns the stable registry id used to resolve this handler from flow
    /// node definitions at runtime.
    fn handler_id(&self) -> &'static str;

    /// Version of this handler's state in the host checkpoint. Changing its
    /// meaning requires an explicit upgrade; resume cannot infer a conversion.
    fn checkpoint_version(&self) -> u32 {
        1
    }

    /// Materialises one source-style node without requiring queued inputs.
    ///
    /// The default implementation rejects materialisation for handlers that do
    /// not expose source-like behaviour.
    async fn materialize_node(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _token: &CancellationToken,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            crate::Failure::from("Flow handler does not support source materialisation.")
                .with_context("handler", self.handler_id()),
        ))
    }

    /// Executes a directly activatable node.
    ///
    /// The default implementation rejects direct activation with
    /// [`UNSUPPORTED_HANDLER_OPERATION`](crate::error_codes::UNSUPPORTED_HANDLER_OPERATION)
    /// for handlers that only support sink or action entry points.
    async fn execute_node(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _activation_values: Option<&HashMap<String, Value>>,
        _token: &CancellationToken,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            crate::Failure::from("Flow handler does not support direct node execution.")
                .with_context("handler", self.handler_id()),
        ))
    }

    /// Executes one sink input on a sink-capable node.
    ///
    /// The default implementation rejects sink execution with
    /// [`UNSUPPORTED_HANDLER_OPERATION`](crate::error_codes::UNSUPPORTED_HANDLER_OPERATION)
    /// for handlers that do not expose sink ports.
    async fn execute_sink(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _input_port: &str,
        _token_value: Retained<Token>,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            crate::Failure::from("Flow handler does not support sink execution.")
                .with_context("handler", self.handler_id()),
        ))
    }

    /// Executes one action port on an action-capable node.
    ///
    /// The default implementation rejects action execution with
    /// [`UNSUPPORTED_HANDLER_OPERATION`](crate::error_codes::UNSUPPORTED_HANDLER_OPERATION)
    /// for handlers that do not expose action ports.
    async fn execute_action(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _action_port: &str,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            crate::Failure::from("Flow handler does not support action execution.")
                .with_context("handler", self.handler_id()),
        ))
    }

    /// Executes one UI-controller action on a controller-capable node.
    ///
    /// Controller actions are not graph ports; bound UI widgets invoke them
    /// through the session runtime controller path.
    async fn execute_controller_action(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _controller_action: &str,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            crate::Failure::from("Flow handler does not support controller actions.")
                .with_context("handler", self.handler_id()),
        ))
    }

    /// Consumes one streaming delta. The runtime does not retain it for final execution.
    /// Application-owned copies must use the node's retention budget.
    async fn receive_input_token(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _input_port: &str,
        _token_value: &Token,
        _token: &CancellationToken,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            crate::Failure::from("Flow handler does not consume streaming inputs.")
                .with_context("handler", self.handler_id()),
        ))
    }
    /// Applies one custom event from an owned provider pump on the driver.
    async fn receive_provider_event(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _value: &Value,
        _token: &CancellationToken,
    ) -> Result<(), crate::Error> {
        Err(crate::Error::invalid_request(
            crate::error_codes::UNSUPPORTED_HANDLER_OPERATION,
            "Handler does not accept custom provider events.",
        ))
    }

    /// Finishes an owned provider stream. A tool continuation may register its next pump.
    async fn provider_complete(
        &self,
        _core: &H,
        _runtime: &mut H::State,
        _node: &FlowNode,
        _definition: &FlowNodeDefinition,
        _token: &CancellationToken,
    ) -> Result<(), crate::Error> {
        Ok(())
    }
}
