// contract.d.ts
export type Cause = {
    "failure": Failure;
} | {
    "foreign": Detail3;
};
export type Detail = {
    "state": "absent";
} | {
    "state": "present";
    "value": unknown;
} | {
    "state": "withheld";
};
export type Detail2 = {
    "state": "absent";
} | {
    "state": "present";
    "value": PartialOutput;
} | {
    "state": "withheld";
};
export type Detail3 = {
    "state": "absent";
} | {
    "state": "present";
    "value": Array<string>;
} | {
    "state": "withheld";
};
export type DispatchState = "not_sent" | "rejected" | "accepted" | "unknown";
export type Exchange = {
    "attempts": number;
    "dispatch": DispatchState;
    "request_id"?: string | null;
    "response_id"?: string | null;
    "retry_after_ms"?: number | null;
    "status"?: number | null;
};
export type Failure = FailureParts;
export type FailureParts = {
    "cause"?: Cause | null;
    "cleanup"?: Failure | null;
    "context"?: {
        [key: string]: unknown;
    };
    "exchange": Exchange;
    "kind": string;
    "message": string;
    "native"?: Detail;
    "origin": Origin;
    "partial"?: Detail2;
    "reporter": Reporter;
    "tool_call"?: ToolCallEvidence | null;
    "tool_code"?: ToolCode | null;
    "watchdog"?: WatchdogFailure | null;
};
export type FlowActionPortDefinition = {
    "display_class"?: FlowPortDisplayClass;
    "long_description"?: string;
    "name": string;
    "short_description"?: string;
};
export type FlowAutomationPortDefinition = {
    "accepted_token_types"?: Array<string>;
    "display_class"?: FlowPortDisplayClass;
    "long_description"?: string;
    "name": string;
    "parameter_name": string;
    "short_description"?: string;
    "token_type": string;
};
export type FlowControllerActionDefinition = {
    "kind": string;
    "long_description"?: string;
    "name": string;
    "short_description"?: string;
};
export type FlowControllerOutputDefinition = {
    "kind": string;
    "long_description"?: string;
    "name": string;
    "short_description"?: string;
};
export type FlowDocument = {
    "description"?: string;
    "edges": Array<FlowEdge>;
    "execution": FlowExecutionPolicy;
    "flow_key": string;
    "layout"?: {
        [key: string]: unknown;
    };
    "metadata"?: unknown;
    "nodes": Array<FlowNode>;
    "output_encoding": OutputEncoding;
    "plain_fragment_delimiter": PlainFragmentDelimiter;
    "title": string;
    "version": number;
    "whitespace_mode": WhitespaceMode;
};
export type FlowDynamicPortGroup = {
    "accepted_token_types"?: Array<string>;
    "count_parameter": string;
    "display_class"?: FlowPortDisplayClass;
    "long_description"?: string;
    "mode": FlowPortMode;
    "name_template": string;
    "parameters"?: Array<FlowParameterDefinition>;
    "phase": FlowPortPhase;
    "short_description"?: string;
    "token_type": string;
};
export type FlowDynamicSignalPortGroup = {
    "count_parameter": string;
    "display_class"?: FlowPortDisplayClass;
    "long_description"?: string;
    "name_template": string;
    "short_description"?: string;
};
export type FlowEdge = {
    "id": string;
    "kind": FlowEdgeKind;
    "order": number;
    "queue"?: FlowQueueLimits;
    "source_node_id": string;
    "source_port": string;
    "target_node_id": string;
    "target_port": string;
};
export type FlowEdgeKind = "token" | "signal";
export type FlowExecutionLimits = {
    "node_retained_bytes": number;
    "pending_events": number;
    "provider_queue": FlowQueueLimits;
    "retained_bytes": number;
};
export type FlowExecutionPolicy = {
    "limits": FlowExecutionLimits;
    "source_order": Array<string>;
};
export type FlowFailurePolicy = "fail" | "emit" | "skip";
export type FlowFailurePort = {
    "name": string;
    "phase": FlowPortPhase;
};
export type FlowNode = {
    "definition_name": string;
    "failure_policy"?: FlowFailurePolicy;
    "id": string;
    "instance_name": string;
    "parameter_values": {
        [key: string]: unknown;
    };
    "port_names"?: FlowNodePortNames;
    "port_order"?: FlowNodePortOrder;
    "port_parameter_values"?: FlowNodePortParameterValues;
};
export type FlowNodeClass = "source" | "control" | "hybrid" | "instrument" | "inline" | "logic" | "sink";
export type FlowNodeDefinition = {
    "action_ports": Array<FlowActionPortDefinition>;
    "activation_parameters": Array<string>;
    "automation_ports"?: Array<FlowAutomationPortDefinition>;
    "class_name": string;
    "controller_actions"?: Array<FlowControllerActionDefinition>;
    "controller_outputs"?: Array<FlowControllerOutputDefinition>;
    "dynamic_action_ports"?: Array<FlowDynamicSignalPortGroup>;
    "dynamic_input_ports": Array<FlowDynamicPortGroup>;
    "dynamic_output_ports": Array<FlowDynamicPortGroup>;
    "dynamic_signal_ports"?: Array<FlowDynamicSignalPortGroup>;
    "failure_ports"?: Array<FlowFailurePort>;
    "handler_id": string;
    "input_ports": Array<FlowPort>;
    "interfaces": Array<string>;
    "kind": FlowNodeClass;
    "long_description": string;
    "output_ports": Array<FlowPort>;
    "parameters": Array<FlowParameterDefinition>;
    "short_description": string;
    "signal_ports": Array<FlowSignalPortDefinition>;
};
export type FlowNodeFailure = {
    "code": string;
    "failure": Failure;
    "id": string;
    "node_id": string;
    "operation": string;
    "phase": FlowPortPhase;
};
export type FlowNodePortNames = {
    "action"?: {
        [key: string]: string;
    };
    "automation"?: {
        [key: string]: string;
    };
    "input"?: {
        [key: string]: string;
    };
    "output"?: {
        [key: string]: string;
    };
    "signal"?: {
        [key: string]: string;
    };
};
export type FlowNodePortOrder = {
    "action"?: Array<string>;
    "automation"?: Array<string>;
    "input"?: Array<string>;
    "output"?: Array<string>;
    "signal"?: Array<string>;
};
export type FlowNodePortParameterValues = {
    "input"?: {
        [key: string]: {
            [key: string]: unknown;
        };
    };
    "output"?: {
        [key: string]: {
            [key: string]: unknown;
        };
    };
};
export type FlowParameterDataType = {
    "item_type"?: FlowParameterDataType;
    "kind": string;
    "value_type"?: FlowParameterDataType;
};
export type FlowParameterDefinition = {
    "controller"?: FlowParameterEditor;
    "datatype": FlowParameterDataType;
    "editor": FlowParameterEditor;
    "long_description"?: string;
    "name": string;
    "shapes_output"?: boolean;
    "short_description"?: string;
};
export type FlowParameterEditor = {
    "default_value"?: unknown;
    "kind": FlowParameterEditorKind;
    "max"?: number;
    "min"?: number;
    "source"?: string;
    "values"?: Array<string>;
};
export type FlowParameterEditorKind = "boolean" | "unsigned" | "input_port_count" | "output_port_count" | "enum" | "list" | "media_preview" | "string" | "text" | "text_input" | "properties" | "query";
export type FlowPort = {
    "accepted_token_types"?: Array<string>;
    "display_class"?: FlowPortDisplayClass;
    "formatter"?: FlowPortFormatter;
    "kind": FlowPortKind;
    "long_description"?: string;
    "mode": FlowPortMode;
    "name": string;
    "parameters"?: Array<FlowParameterDefinition>;
    "phase": FlowPortPhase;
    "short_description"?: string;
    "token_type": string;
};
export type FlowPortDisplayClass = "source" | "inline" | "sink";
export type FlowPortFormatter = {
    "default"?: FlowPromptTemplateDefinition;
    "kind": FlowPortFormatterKind;
    "variants"?: {
        [key: string]: FlowPromptTemplateDefinition;
    };
};
export type FlowPortFormatterKind = "prompt_template";
export type FlowPortKind = "input" | "output";
export type FlowPortMode = "final_value" | "stream";
export type FlowPortPhase = "snapshot" | "execution";
export type FlowPromptListTemplateNode = {
    "binding": string;
    "item_bindings"?: Array<string>;
    "separator": string;
    "template": FlowPromptTemplateNode;
};
export type FlowPromptOptionalTemplateNode = {
    "binding": string;
    "template": FlowPromptTemplateNode;
};
export type FlowPromptSequenceTemplateNode = {
    "items": Array<FlowPromptTemplateNode>;
    "separator": string;
};
export type FlowPromptTemplateDefinition = {
    "bindings"?: Array<string>;
    "template": FlowPromptTemplateNode;
};
export type FlowPromptTemplateNode = {
    "kind": "text";
    "text": string;
} | {
    "items": Array<FlowPromptTemplateNode>;
    "kind": "sequence";
    "separator": string;
} | {
    "binding": string;
    "kind": "optional";
    "template": FlowPromptTemplateNode;
} | {
    "binding": string;
    "item_bindings"?: Array<string>;
    "kind": "list";
    "separator": string;
    "template": FlowPromptTemplateNode;
};
export type FlowPromptTextTemplateNode = {
    "text": string;
};
export type FlowQueueLimits = {
    "bytes": number;
    "items": number;
    "max_event_bytes": number;
    "policy": FlowQueuePolicy;
};
export type FlowQueuePolicy = "backpressure" | "drop_oldest";
export type FlowSignalPortDefinition = {
    "display_class"?: FlowPortDisplayClass;
    "long_description"?: string;
    "name": string;
    "short_description"?: string;
};
export type FlowValidationIssue = {
    "code": string;
    "edge_id"?: string;
    "message": string;
    "node_id"?: string;
};
export type FlowValidationResult = {
    "issues": Array<FlowValidationIssue>;
    "valid": boolean;
};
export type Origin = {
    "backend"?: string | null;
    "model"?: string | null;
    "operation"?: string | null;
    "provider"?: string | null;
};
export type OutputEncoding = "markdown" | "xml" | "plain";
export type PartialOutput = {
    "blocks"?: Array<unknown>;
    "text"?: string;
};
export type PlainFragmentDelimiter = "comma" | "blank_line" | "newline" | "space" | "none";
export type Reporter = "battersea" | "provider" | "tool";
export type ToolCallEvidence = {
    "call_id": string;
    "outcome": ToolCallOutcome;
    "request_id"?: string | null;
    "tool_name": string;
};
export type ToolCallOutcome = "not_dispatched" | "completed" | "uncertain";
export type ToolCode = "invalid_tool_continuation" | "tool_continuation_conflict" | "tool_continuation_storage" | "tool_continuation_unresolved" | "tool_continuation_expired" | "unsupported_tool_continuation" | "tool_approval_conflict" | "tool_approval_storage" | "tool_approval_unresolved" | "invalid_tool_approval" | "tool_approval_denied" | "tool_approval_pending" | "tool_approval_expired" | "tool_approval_capacity" | "invalid_tool_rounds" | "duplicate_tool" | "invalid_tool_schema" | "invalid_tool_definition" | "unoffered_tool_choice" | "malformed_tool_call" | "tool_use_disabled" | "invalid_tool_call_id" | "unoffered_tool" | "tool_outside_choice" | "invalid_tool_arguments" | "invalid_tool_result" | "unsupported_tool_content" | "unregistered_tool" | "tool_transcript_too_large" | "tool_rounds_exceeded";
export type WatchdogFailure = {
    "limit_ms": number;
};
export type WhitespaceMode = "trim" | "preserve" | "compact";

// defaults.d.ts
export declare const FLOW_DOCUMENT_VERSION = 3;
export declare const DEFAULT_FLOW_EXECUTION_LIMITS: {
    pending_events: number;
    retained_bytes: number;
    node_retained_bytes: number;
    provider_queue: {
        items: number;
        bytes: number;
        max_event_bytes: number;
        policy: "backpressure";
    };
};

// execution.d.ts
import type { FlowDocument, FlowExecutionPolicy, FlowFailurePolicy, FlowNodeDefinition } from "./contract.js";
/** Execution policy for a newly authored document. */
export declare function createFlowExecutionPolicy(sourceOrder?: string[]): FlowExecutionPolicy;
/** Version admission; complete graph validation belongs to the catalogue. */
export declare function requireSupportedFlowVersion(document: Pick<FlowDocument, "version" | "execution">): void;
export declare function requireFlowFailurePolicy(value: unknown): FlowFailurePolicy;
/** Mirrors the callback phases validated by the Rust execution contract. */
export declare function canEmitNodeFailure(definition: FlowNodeDefinition): boolean;

// fixtures.d.ts
export declare const flows: {
    edges: never[];
    execution: {
        limits: {
            node_retained_bytes: number;
            pending_events: number;
            provider_queue: {
                bytes: number;
                items: number;
                max_event_bytes: number;
                policy: "backpressure";
            };
            retained_bytes: number;
        };
        source_order: string[];
    };
    flow_key: string;
    layout: {
        "editor.example": {
            position: number[];
            viewport: {
                zoom: number;
            };
        };
    };
    metadata: {
        application: {
            tags: string[];
        };
    };
    nodes: {
        definition_name: string;
        id: string;
        instance_name: string;
        parameter_values: {
            label: string;
        };
    }[];
    output_encoding: "xml";
    plain_fragment_delimiter: "blank_line";
    title: string;
    version: number;
    whitespace_mode: "preserve";
}[];

// index.d.ts
export type * from "./contract.js";
export { tokenConnectionCompatible } from "./ports.js";
export { FLOW_DOCUMENT_VERSION } from "./defaults.js";
export { createFlowExecutionPolicy, requireSupportedFlowVersion, requireFlowFailurePolicy, canEmitNodeFailure } from "./execution.js";
export type * as Runtime from "./runtime-contract.js";
export { applyRuntimeDelta, applyRuntimeUpdate, RuntimeResyncRequired } from "./runtime-view.js";
export type * as Operations from "./operation-contract.js";
export type * as Tools from "./tools-contract.js";
export { MCP_PROTOCOL_REVISION, TOOL_PROFILES_META_KEY } from "./tools-defaults.js";
export { toolProfiles } from "./tools.js";

// operation-contract.d.ts
export type Operation = {
    "confirmation"?: boolean;
    "description": string;
    "effect": Effect;
    "idempotent": boolean;
    "input": {
        "type": "object";
        [key: string]: unknown;
    };
    "locality": Locality;
    "name": OperationName;
    "open_world": boolean;
    "output"?: Schema | null;
    "policies"?: Array<string>;
    "positional"?: Array<string>;
    "preview"?: boolean;
    "refusals"?: {
        [key: string]: Category;
    };
    "scopes"?: Array<string>;
    "streams"?: boolean;
    "title"?: string | null;
};
export type Category = "usage" | "invalid_input" | "not_found" | "conflict" | "refused" | "unavailable" | "interrupted" | "configuration" | "internal";
export type Effect = "query" | "mutation" | "administrative" | "destructive";
export type Locality = "workspace" | "daemon";
export type OperationName = string;
export type Schema = {
    [key: string]: unknown;
} | boolean;

// ports.d.ts
/** Nominal token compatibility, including pass-through outputs with inferred input types. */
export declare function tokenConnectionCompatible(sourceTokenType: string, sourceNodeInputAccepted: readonly string[], targetAccepted: readonly string[]): boolean;

// runtime-contract.d.ts
export type Budget = {
    "limit": Money;
    "reserved_micros": number;
    "spent_micros": number;
};
export type BudgetRule = {
    "backends": Array<string>;
    "flows": Array<string>;
    "limit": Money;
};
export type Change = {
    "kind": "upsert";
    "record": RuntimeRecord;
} | {
    "id": string;
    "kind": "remove";
};
export type Content = {
    "byte_length": number;
    "masked"?: string;
    "sha256": string;
};
export type Context = {
    "activation_id": string;
    "flow_key": string;
    "node_id"?: string;
    "session_id"?: string;
};
export type Cost = {
    "reason": string;
    "source": "unknown";
} | {
    "amount": Money;
    "source": "provider_reported";
} | {
    "amount": Money;
    "catalogue_version": string;
    "effective_date": string;
    "source": "calculated";
};
export type Cursor = {
    "epoch": string;
    "revision": string;
};
export type Delta = {
    "base": Cursor;
    "changes": Array<Change>;
    "cursor": Cursor;
};
export type Direction = "input" | "output";
export type EdgeClose = {
    "delivered": boolean;
    "failed": boolean;
};
export type EdgeMarking = {
    "close"?: EdgeClose;
    "queued": number;
};
export type Ledger = {
    "budgets": {
        [key: string]: Budget;
    };
    "max_requests": number;
    "requests": {
        [key: string]: Reservation;
    };
    "version": number;
};
export type MaskConfig = {
    "max_content_bytes": number;
    "replacements": {
        [key: string]: string;
    };
};
export type Money = {
    "currency": string;
    "micros": number;
};
export type OtlpConfig = {
    "endpoint": string;
    "max_batch_bytes": number;
    "max_queued_batches": number;
    "timeout_ms": number;
};
export type PortAction = "emit" | "receive" | "skip" | "drop" | "close";
export type Price = {
    "cache_write_input_micros_per_million"?: number;
    "cached_input_micros_per_million"?: number;
    "currency": string;
    "input_micros_per_million": number;
    "output_micros_per_million": number;
    "request_micros": number;
};
export type PriceCatalogue = {
    "effective_date": string;
    "prices": {
        [key: string]: Price;
    };
    "source": string;
    "version": string;
};
export type PriceSource = {
    "format": "battersea";
    "path": string;
} | {
    "effective_date": string;
    "format": "litellm";
    "path": string;
};
export type Reservation = {
    "budgets": Array<string>;
    "ceiling": Money;
    "reconciliation"?: string;
    "request_id": string;
    "state": ReservationState;
};
export type ReservationState = {
    "status": "reserved";
} | {
    "status": "ambiguous";
} | {
    "cost": Cost;
    "status": "settled";
} | {
    "reason": string;
    "status": "released";
};
export type Retention = {
    "max_age_ms": number;
    "max_delta_bytes": number;
    "max_deltas": number;
    "max_record_bytes": number;
    "max_records": number;
};
export type RetryState = {
    "kind": "none";
} | {
    "at_ms": number;
    "attempt": number;
    "kind": "scheduled";
} | {
    "kind": "ambiguous";
};
export type RuntimeRecord = {
    "context": Context;
    "id": string;
    "started_at_ms": number;
    "state": State;
    "updated_at_ms": number;
};
export type Snapshot = {
    "cursor": Cursor;
    "records": Array<RuntimeRecord>;
};
export type State = {
    "kind": "activation";
    "status": Status;
} | {
    "error_code"?: string;
    "failure_handled"?: boolean;
    "failure_policy"?: "fail" | "emit" | "skip";
    "kind": "node";
    "status": Status;
} | {
    "action": PortAction;
    "content"?: Content;
    "direction": Direction;
    "kind": "port";
    "port": string;
    "token_type": string;
} | {
    "chunk_timing": TimingSummary;
    "cost": Cost;
    "elapsed_ms": number;
    "first_chunk_ms"?: number;
    "input"?: Content;
    "kind": "request";
    "model": string;
    "operation": string;
    "output"?: Content;
    "provider": string;
    "request_id": string;
    "retry": RetryState;
    "status": Status;
    "usage": Usage;
} | {
    "job_id": string;
    "kind": "media_job";
    "provider": string;
    "retry": RetryState;
    "status": Status;
} | {
    "elapsed_ms": number;
    "idle_limit_ms": number;
    "kind": "watchdog";
    "request_id": string;
    "timed_out": boolean;
} | {
    "call_id": string;
    "kind": "tool";
    "name": string;
    "status": Status;
} | {
    "edges": {
        [key: string]: EdgeMarking;
    };
    "kind": "marking";
} | {
    "attributes": {
        [key: string]: string;
    };
    "category": string;
    "content"?: Content;
    "kind": "diagnostic";
    "message": string;
};
export type Status = "accepted" | "running" | "waiting" | "succeeded" | "failed" | "cancelled" | "interrupted" | "completion_pending";
export type TelemetryConfig = {
    "budgets": {
        [key: string]: BudgetRule;
    };
    "capture"?: MaskConfig;
    "max_accounting_requests": number;
    "otlp"?: OtlpConfig;
    "price_catalogue"?: PriceSource;
    "retention": Retention;
};
export type TimingSummary = {
    "count": number;
    "maximum_ms"?: number;
    "minimum_ms"?: number;
    "total_ms": number;
};
export type Update = {
    "cursor": Cursor;
    "deltas": Array<Delta>;
    "kind": "deltas";
} | {
    "kind": "resync";
    "snapshot": Snapshot;
};
export type Usage = {
    "cache_write_input_tokens"?: number;
    "cached_input_tokens"?: number;
    "cost"?: Money;
    "input_tokens"?: number;
    "output_tokens"?: number;
    "reasoning_output_tokens"?: number;
};

// runtime-view.d.ts
import type { Delta, Snapshot } from "./runtime-contract.js";
export declare class RuntimeResyncRequired extends Error {
    constructor();
}
/** Returns a replacement snapshot; stale, duplicate and missing deltas cannot mutate it. */
export declare function applyRuntimeDelta(snapshot: Snapshot, delta: Delta): Snapshot;
export declare function applyRuntimeUpdate(snapshot: Snapshot | null, update: import("./runtime-contract.js").Update): Snapshot;

// tools-contract.d.ts
export type Icon = {
    "mimeType"?: string;
    "sizes"?: Array<string>;
    "src": string;
    "theme"?: IconTheme;
};
export type IconTheme = "light" | "dark";
export type Tool = {
    "_meta"?: {
        [key: string]: unknown;
    };
    "annotations"?: ToolAnnotations;
    "description"?: string;
    "icons"?: Array<Icon>;
    "inputSchema": {
        [key: string]: unknown;
    };
    "name": string;
    "outputSchema"?: {
        [key: string]: unknown;
    };
    "title"?: string;
};
export type ToolAnnotations = {
    "destructiveHint"?: boolean;
    "idempotentHint"?: boolean;
    "openWorldHint"?: boolean;
    "readOnlyHint"?: boolean;
    "title"?: string;
};

// tools-defaults.d.ts
export declare const MCP_PROTOCOL_REVISION = "2026-07-28";
export declare const TOOL_PROFILES_META_KEY = "io.github.thirtytwobits.battersea/profiles";

// tools.d.ts
import type { Tool } from "./tools-contract.js";
/**
 * The agent profiles permitted to call `tool`, or `undefined` when its profiles entry is not a
 * list of names. A tool that lists no profiles is permitted to none.
 */
export declare function toolProfiles(tool: Pick<Tool, "_meta">): string[] | undefined;
