use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::module::WriteOptions;
use rquickjs::{Context, Ctx, Error, Exception, Function, Module, Object, Promise, Runtime, Value};
use serde_json::Value as Json;

use super::catalog::Invocation;
use super::common::invalid;
use super::schema::RpcContract;
use super::services::{Execution, PublishedEvent, TimelineAppendBatch};
use super::timeline;
use crate::app_error::{AppCommandError, AppErrorCode};

pub(super) const MAX_MODULE_BYTES: usize = 256 * 1024;
const MEMORY_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionLane {
    Critical,
    Rpc,
    Observer,
}

#[derive(Clone, Copy, Debug)]
pub struct ByteBudget {
    pub input: usize,
    pub output: usize,
}

#[derive(Clone)]
pub struct RuntimeCallSpec {
    pub lane: ExecutionLane,
    pub budget: ByteBudget,
    pub timeout: Duration,
    pub null_on_undefined: bool,
    pub conversation_id: Option<i32>,
    pub(super) folder_id: Option<i32>,
    pub(super) timeline_enabled: bool,
    pub(super) services_enabled: bool,
    pub(super) events_enabled: bool,
    pub(super) execution: Option<Arc<Execution>>,
    pub(super) reject_non_json_null: bool,
}

impl RuntimeCallSpec {
    pub(super) fn new(lane: ExecutionLane, conversation_id: Option<i32>) -> Self {
        Self {
            lane,
            budget: ByteBudget {
                input: 64 * 1024,
                output: 64 * 1024,
            },
            timeout: Duration::from_millis(500),
            null_on_undefined: lane != ExecutionLane::Rpc,
            conversation_id,
            folder_id: None,
            timeline_enabled: false,
            services_enabled: false,
            events_enabled: false,
            execution: None,
            reject_non_json_null: false,
        }
    }

    pub(super) fn with_folder(mut self, folder_id: Option<i32>) -> Self {
        self.folder_id = folder_id;
        self
    }
}

#[derive(Debug)]
pub struct ExecutionOutput {
    pub value: Json,
    pub(super) folder_id: Option<i32>,
    pub(super) events: Vec<PublishedEvent>,
    pub(super) timeline_appends: Vec<TimelineAppendBatch>,
    pub(super) participants: Vec<Invocation>,
    pub(super) deadline: Instant,
}

/// Only this module can construct bytecode, from source using the same QuickJS build.
#[derive(Clone, Debug)]
pub(super) struct Bytecode(Arc<[u8]>);

impl Bytecode {
    pub fn compile(entry: &str, code: &str) -> Result<Self, AppCommandError> {
        if code.len() > MAX_MODULE_BYTES || code.trim().is_empty() || code.contains('\0') {
            return Err(invalid("Invalid plugin server module"));
        }
        let (_runtime, context) = isolated(Instant::now() + Duration::from_millis(500))?;
        context
            .with(|ctx| Module::declare(ctx, entry, code)?.write(WriteOptions::default()))
            .map(|bytes| Self(bytes.into()))
            .map_err(|_| invalid("Could not compile the plugin server module"))
    }

    pub fn execute(
        &self,
        api_version: u32,
        method: &str,
        input: &Json,
        settings: Option<&Json>,
        contract: Option<&RpcContract>,
        spec: RuntimeCallSpec,
    ) -> Result<Json, AppCommandError> {
        let input_json = serde_json::to_vec(input).map_err(|_| invalid("Invalid plugin input"))?;
        if input_json.len() > spec.budget.input {
            return Err(invalid("Plugin input exceeds its size limit"));
        }
        if let Some(contract) = contract {
            contract.check_input(method, input)?;
        }
        let settings =
            serde_json::to_vec(&settings).map_err(|_| invalid("Invalid plugin settings"))?;
        let deadline = spec.execution.as_ref().map_or_else(
            || Instant::now() + spec.timeout,
            |execution| execution.deadline,
        );
        let (_runtime, context) = isolated(deadline)?;
        let appends = Rc::new(RefCell::new(Vec::new()));
        let invalid_append = Rc::new(Cell::new(None));
        let output = context.with(|ctx| -> rquickjs::Result<String> {
            let invocation_context = if api_version >= 2 {
                let invocation_context = Object::new(ctx.clone())?;
                invocation_context.set(
                    "conversationId",
                    spec.conversation_id.map_or_else(
                        || Value::new_null(ctx.clone()),
                        |id| Value::new_int(ctx.clone(), id),
                    ),
                )?;
                let freeze: Function<'_> = ctx.eval("Object.freeze")?;
                if let Some(execution) = &spec.execution {
                    execution.attach(&ctx, &invocation_context, &freeze, &spec)?;
                }
                if spec.conversation_id.is_some() && spec.timeline_enabled {
                    let timeline = Object::new(ctx.clone())?;
                    let appends = appends.clone();
                    let invalid_append = invalid_append.clone();
                    let execution = spec.execution.clone();
                    let append = Function::new(ctx.clone(), move |item: Value<'_>| {
                        let ctx = item.ctx().clone();
                        let collect = || -> rquickjs::Result<()> {
                            let serialized = if let Some(execution) = &execution {
                                execution.stringify(&ctx, item)?
                            } else {
                                ctx.json_stringify(item)?
                            }
                            .ok_or_else(|| {
                                Exception::throw_type(&ctx, "Expected a JSON timeline item")
                            })?
                            .to_string()?;
                            let mut pending = appends.borrow_mut();
                            let error = if serialized.len() > timeline::MAX_APPEND_BYTES {
                                Some("Timeline item data exceeds 64 KiB")
                            } else if pending.len() >= timeline::MAX_ITEMS {
                                Some("A plugin call can append up to 64 timeline items")
                            } else {
                                None
                            };
                            if let Some(error) = error {
                                invalid_append.set(Some(error));
                                return Err(Exception::throw_range(&ctx, error));
                            }
                            pending.push(serialized);
                            Ok(())
                        };
                        let result = collect();
                        if result.is_err() && invalid_append.get().is_none() {
                            invalid_append.set(Some("Invalid timeline item"));
                        }
                        result
                    })?;
                    timeline.set("append", append)?;
                    invocation_context
                        .set("timeline", freeze.call::<_, Object<'_>>((timeline,))?)?;
                }
                Some(freeze.call::<_, Object<'_>>((invocation_context,))?)
            } else {
                None
            };
            // SAFETY: Bytecode is private and is produced only by Module::write in this process.
            let module = unsafe { Module::load(ctx.clone(), &self.0) }?;
            let (module, initialized) = module.eval()?;
            resolve(&ctx, initialized, deadline)?;
            let handle: Function<'_> = module.get("handle")?;
            let input = ctx.json_parse(input_json)?;
            let settings = ctx.json_parse(settings)?;
            let result: Value<'_> = if let Some(invocation_context) = invocation_context {
                handle.call((method, input, settings, invocation_context))?
            } else {
                handle.call((method, input, settings))?
            };
            let result = match result.as_promise() {
                Some(promise) => resolve(&ctx, promise.clone(), deadline)?,
                None => result,
            };
            if result.is_undefined() && spec.null_on_undefined {
                return Ok("null".into());
            }
            let explicit_null = result.is_null();
            let output = if let Some(execution) = &spec.execution {
                execution.stringify(&ctx, result)?
            } else {
                ctx.json_stringify(result)?
            }
            .ok_or_else(|| Error::new_from_js("undefined", "JSON"))?
            .to_string()?;
            if spec.reject_non_json_null && output == "null" && !explicit_null {
                return Err(Error::new_from_js("plugin hook result", "JSON object"));
            }
            Ok(output)
        });
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        if let Some(error) = invalid_append.get() {
            return Err(invalid(error));
        }
        let output = output.map_err(|_| failed())?;
        if output.len() > spec.budget.output {
            return Err(invalid("Plugin response exceeds its size limit"));
        }
        let value = serde_json::from_str(&output).map_err(|_| failed())?;
        if let Some(contract) = contract {
            contract.check_output(method, &value)?;
        }
        if let Some(execution) = spec.execution {
            execution.record_timeline(appends.take())?;
        }
        Ok(value)
    }
}

fn isolated(deadline: Instant) -> Result<(Runtime, Context), AppCommandError> {
    let runtime = Runtime::new().map_err(|_| failed())?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime).map_err(|_| failed())?;
    Ok((runtime, context))
}

fn resolve<'js>(
    ctx: &Ctx<'js>,
    promise: Promise<'js>,
    deadline: Instant,
) -> rquickjs::Result<Value<'js>> {
    while Instant::now() < deadline {
        if let Some(result) = promise.result() {
            return result;
        }
        if !ctx.execute_pending_job() {
            break;
        }
    }
    Err(Error::WouldBlock)
}

pub(super) fn timed_out() -> AppCommandError {
    AppCommandError::new(
        AppErrorCode::TaskExecutionFailed,
        "The plugin exceeded its execution time limit",
    )
}

fn failed() -> AppCommandError {
    AppCommandError::new(
        AppErrorCode::TaskExecutionFailed,
        "The plugin failed to return a JSON response",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call_with_settings(
        entry: &str,
        code: &str,
        method: &str,
        input: &Json,
        settings: Option<&Json>,
        contract: Option<&RpcContract>,
    ) -> Result<Json, AppCommandError> {
        Bytecode::compile(entry, code)?.execute(
            1,
            method,
            input,
            settings,
            contract,
            RuntimeCallSpec::new(ExecutionLane::Rpc, None),
        )
    }

    #[test]
    fn cached_bytecode_isolates_globals_and_passes_frozen_context() {
        let module = Bytecode::compile("fixture.mjs", "let count = 0; export function handle(_method, _input, _settings, ctx) { return [++count, ctx.conversationId, Object.isFrozen(ctx)]; }").unwrap();
        for id in [Some(42), None] {
            let result = module
                .execute(
                    2,
                    "run",
                    &Json::Null,
                    None,
                    None,
                    RuntimeCallSpec::new(ExecutionLane::Rpc, id),
                )
                .unwrap();
            assert_eq!(result, json!([1, id, true]));
        }
        assert!(Bytecode::compile("fixture.mjs", "export function handle( {").is_err());
    }
    #[test]
    fn resolves_json_promises_without_ambient_host_apis() {
        let output = call_with_settings(
            "fixture.mjs",
            "export async function handle(method, input) { return [method, input, typeof fetch, typeof process]; }",
            "echo",
            &json!({ "value": 42 }),
            None,
            None,
        ).unwrap();
        assert_eq!(
            output,
            json!(["echo", { "value": 42 }, "undefined", "undefined"])
        );
    }

    #[test]
    fn interrupts_a_nonterminating_handler() {
        let error = call_with_settings(
            "fixture.mjs",
            "export function handle() { while (true) {} }",
            "loop",
            &Json::Null,
            None,
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("execution time limit"));
    }

    #[test]
    fn rejects_excessive_responses_and_unknown_imports() {
        for code in [
            "export const handle = () => 'a'.repeat(65536)",
            "import fs from 'node:fs'; export const handle = () => fs",
        ] {
            assert!(
                call_with_settings("fixture.mjs", code, "test", &Json::Null, None, None).is_err()
            );
        }
    }
}
