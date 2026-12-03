use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{function::Opt, Ctx, Exception, Function, Object, Value};
use serde_json::Value as Json;

use super::events::{PublishedEvent, Target, MAX_EVENTS, MAX_PAYLOAD_BYTES};
use super::{provider, requirements, MAX_SERVICE_CALLS, MAX_SERVICE_CALL_DEPTH};
use crate::app_error::AppCommandError;
use crate::host_plugins::catalog::{invocation_plugin, plugin_not_found, Invocation};
use crate::host_plugins::common::invalid;
use crate::host_plugins::runtime::{self, ExecutionLane, ExecutionOutput, RuntimeCallSpec};
use crate::host_plugins::{timeline, HostPlugins};

const MAX_SERVICE_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(in crate::host_plugins) struct TimelineAppendBatch {
    pub invocation: Invocation,
    pub entries: Vec<timeline::Append>,
}

#[derive(Default)]
struct Progress {
    stack: Vec<Invocation>,
    participants: Vec<Invocation>,
    events: Vec<PublishedEvent>,
    timeline_appends: Vec<TimelineAppendBatch>,
    service_calls: usize,
    service_bytes: usize,
    event_count: usize,
}

pub(in crate::host_plugins) struct Execution {
    host: Arc<HostPlugins>,
    progress: Mutex<Progress>,
    encoding: Mutex<()>,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    lane: ExecutionLane,
    pub deadline: Instant,
}

impl Execution {
    pub(in crate::host_plugins) fn run(
        host: Arc<HostPlugins>,
        invocation: Invocation,
        input: Json,
        spec: RuntimeCallSpec,
    ) -> Result<ExecutionOutput, AppCommandError> {
        let execution = Arc::new(Self {
            host,
            progress: Mutex::default(),
            encoding: Mutex::default(),
            deadline: Instant::now() + spec.timeout.min(Duration::from_millis(500)),
            conversation_id: spec.conversation_id,
            folder_id: spec.folder_id,
            lane: spec.lane,
        });
        let value = execution.invoke(invocation, input, spec)?;
        let mut progress = execution
            .progress
            .lock()
            .expect("plugin execution progress");
        let output = ExecutionOutput {
            value,
            folder_id: execution.folder_id,
            events: std::mem::take(&mut progress.events),
            timeline_appends: std::mem::take(&mut progress.timeline_appends),
            deadline: execution.deadline,
            participants: std::mem::take(&mut progress.participants),
        };
        drop(progress);
        if output.participants.len() > 1 {
            execution.host.inspect_catalog(|catalog| {
                for participant in &output.participants {
                    invocation_plugin(catalog, participant)?;
                }
                Ok(())
            })?;
        }
        Ok(output)
    }

    fn invoke(
        self: &Arc<Self>,
        invocation: Invocation,
        input: Json,
        mut spec: RuntimeCallSpec,
    ) -> Result<Json, AppCommandError> {
        if Instant::now() >= self.deadline {
            return Err(runtime::timed_out());
        }
        self.progress
            .lock()
            .expect("plugin execution progress")
            .stack
            .push(invocation.clone());
        spec.execution = Some(self.clone());
        let result = self
            .host
            .execute_plugin(&invocation, &input, spec)
            .and_then(|value| {
                self.host.inspect_catalog(|catalog| {
                    invocation_plugin(catalog, &invocation)?;
                    Ok(value)
                })
            });
        let mut progress = self.progress.lock().expect("plugin execution progress");
        progress.stack.pop();
        if result.is_ok() {
            progress.participants.push(invocation);
        }
        result
    }

    fn charge_service_bytes(&self, bytes: usize) -> Result<(), AppCommandError> {
        let mut progress = self.progress.lock().expect("plugin execution progress");
        progress.service_bytes = progress.service_bytes.saturating_add(bytes);
        if progress.service_bytes > MAX_SERVICE_BYTES {
            return Err(invalid(
                "Plugin service calls exceed their shared 64 KiB message budget",
            ));
        }
        Ok(())
    }

    fn call_service(
        self: &Arc<Self>,
        name: &str,
        method: String,
        input: Json,
    ) -> Result<Json, AppCommandError> {
        let stack = {
            let mut progress = self.progress.lock().expect("plugin execution progress");
            if progress.service_calls >= MAX_SERVICE_CALLS {
                return Err(invalid(
                    "A plugin invocation can make at most 8 service calls",
                ));
            }
            progress.service_calls += 1;
            if progress.stack.len() > MAX_SERVICE_CALL_DEPTH {
                return Err(invalid("Plugin service call depth exceeds 2"));
            }
            progress.stack.clone()
        };
        self.charge_service_bytes(
            serde_json::to_vec(&input)
                .map_err(|_| invalid("Invalid service input"))?
                .len(),
        )?;
        let caller = stack.last().expect("active plugin invocation");
        let invocation = self.host.inspect_catalog(|catalog| {
            let plugin = invocation_plugin(catalog, caller)?;
            let dependency = requirements(plugin)
                .find(|dependency| dependency.service == name)
                .ok_or_else(|| invalid("Plugin service is not a declared dependency"))?;
            let (owner, contract) = provider(
                catalog,
                name,
                &caller.id,
                dependency.provider_plugin_id.as_deref(),
            )
            .filter(|(_, contract)| contract.version >= dependency.min_version)
            .ok_or_else(|| {
                AppCommandError::not_found("Plugin service is unavailable at the required version")
            })?;
            if !contract.methods.contains(&method) {
                return Err(invalid("Method is not exposed by the plugin service"));
            }
            if stack.iter().any(|active| active.id == owner.manifest.id) {
                return Err(invalid(
                    "Plugin service call would revisit an active plugin",
                ));
            }
            Invocation::new(owner, method).ok_or_else(plugin_not_found)
        })?;
        let mut spec =
            RuntimeCallSpec::new(self.lane, self.conversation_id).with_folder(self.folder_id);
        spec.null_on_undefined = false;
        self.invoke(invocation, input, spec)
    }

    fn active(&self) -> Invocation {
        self.progress
            .lock()
            .expect("plugin execution progress")
            .stack
            .last()
            .expect("active plugin invocation")
            .clone()
    }

    pub(in crate::host_plugins) fn record_timeline(
        &self,
        appends: Vec<String>,
    ) -> Result<(), AppCommandError> {
        if appends.is_empty() {
            return Ok(());
        }
        let active = self.active();
        let entries = self.host.inspect_catalog(|catalog| {
            let plugin = invocation_plugin(catalog, &active)?;
            appends
                .iter()
                .map(|item| {
                    let item: Json =
                        serde_json::from_str(item).map_err(|_| invalid("Invalid timeline item"))?;
                    if !item.is_object() {
                        return Err(invalid("Expected a JSON timeline item object"));
                    }
                    let append: timeline::Append = serde_json::from_value(item)
                        .map_err(|_| invalid("Invalid timeline item"))?;
                    append.validate(&plugin.assets.timeline_renderers)?;
                    Ok(append)
                })
                .collect::<Result<Vec<_>, _>>()
        })?;
        self.progress
            .lock()
            .expect("plugin execution progress")
            .timeline_appends
            .push(TimelineAppendBatch {
                invocation: active,
                entries,
            });
        Ok(())
    }

    fn emit(&self, name: String, payload: Json, target: Target) -> Result<(), AppCommandError> {
        let active = self.active();
        let contract = self.host.inspect_catalog(|catalog| {
            let plugin = invocation_plugin(catalog, &active)?;
            plugin
                .assets
                .event_contracts
                .get(&name)
                .cloned()
                .ok_or_else(|| invalid("Plugin event is not declared"))
        })?;
        let event = contract.prepare(&active.id, name, payload, target)?;
        event.check_scope(self.conversation_id, self.folder_id)?;
        let mut progress = self.progress.lock().expect("plugin execution progress");
        if progress.event_count >= MAX_EVENTS {
            return Err(invalid("A plugin invocation can publish up to 16 events"));
        }
        progress.events.push(event);
        progress.event_count += 1;
        Ok(())
    }

    pub(in crate::host_plugins) fn attach<'js>(
        self: &Arc<Self>,
        ctx: &Ctx<'js>,
        host: &Object<'js>,
        freeze: &Function<'js>,
        spec: &RuntimeCallSpec,
    ) -> rquickjs::Result<()> {
        if spec.services_enabled {
            let services = Object::new(ctx.clone())?;
            let execution = self.clone();
            services.set(
                "call",
                Function::new(
                    ctx.clone(),
                    move |name: String, method: String, input: Value<'js>| {
                        let ctx = input.ctx().clone();
                        let checkpoint = {
                            let progress = execution
                                .progress
                                .lock()
                                .expect("plugin execution progress");
                            (
                                progress.events.len(),
                                progress.timeline_appends.len(),
                                progress.participants.len(),
                            )
                        };
                        let result = (|| {
                            let input = execution.decode_json(input, MAX_SERVICE_BYTES)?;
                            let result = execution
                                .call_service(&name, method, input)
                                .map_err(|error| Exception::throw_type(&ctx, &error.message))?;
                            let encoded = serde_json::to_vec(&result).map_err(|_| {
                                Exception::throw_type(&ctx, "Invalid plugin service response")
                            })?;
                            execution
                                .charge_service_bytes(encoded.len())
                                .map_err(|error| Exception::throw_type(&ctx, &error.message))?;
                            ctx.json_parse(encoded)
                        })();
                        if result.is_err() {
                            let mut progress = execution
                                .progress
                                .lock()
                                .expect("plugin execution progress");
                            progress.events.truncate(checkpoint.0);
                            progress.timeline_appends.truncate(checkpoint.1);
                            progress.participants.truncate(checkpoint.2);
                        }
                        result
                    },
                )?,
            )?;
            host.set("services", freeze.call::<_, Object<'_>>((services,))?)?;
        }

        if spec.events_enabled {
            let events = Object::new(ctx.clone())?;
            let execution = self.clone();
            events.set(
                "emit",
                Function::new(
                    ctx.clone(),
                    move |name: String, payload: Value<'js>, Opt(target): Opt<Value<'js>>| {
                        let ctx = payload.ctx().clone();
                        let payload = execution.decode_json(payload, MAX_PAYLOAD_BYTES)?;
                        let target = match target.filter(|value| !value.is_undefined()) {
                            None => Target::default(),
                            Some(value) => {
                                let value = execution.decode_json(value, 256)?;
                                if !value.is_object() {
                                    return Err(Exception::throw_type(
                                        &ctx,
                                        "Expected a plugin event target object",
                                    ));
                                }
                                serde_json::from_value(value).map_err(|_| {
                                    Exception::throw_type(&ctx, "Invalid plugin event target")
                                })?
                            }
                        };
                        execution
                            .emit(name, payload, target)
                            .map_err(|error| Exception::throw_type(&ctx, &error.message))
                    },
                )?,
            )?;
            host.set("events", freeze.call::<_, Object<'_>>((events,))?)?;
        }
        Ok(())
    }

    pub(in crate::host_plugins) fn stringify<'js>(
        &self,
        ctx: &Ctx<'js>,
        value: Value<'js>,
    ) -> rquickjs::Result<Option<rquickjs::String<'js>>> {
        let _guard = self.encoding.try_lock().map_err(|_| {
            Exception::throw_type(
                ctx,
                "Plugin host calls are unavailable during JSON serialization",
            )
        })?;
        ctx.json_stringify(value)
    }

    fn decode_json(&self, value: Value<'_>, limit: usize) -> rquickjs::Result<Json> {
        let ctx = value.ctx().clone();
        let serialized = self
            .stringify(&ctx, value)?
            .ok_or_else(|| Exception::throw_type(&ctx, "Expected a JSON plugin value"))?
            .to_string()?;
        if serialized.len() > limit {
            return Err(Exception::throw_range(
                &ctx,
                "Plugin value exceeds its byte limit",
            ));
        }
        serde_json::from_str(&serialized)
            .map_err(|_| Exception::throw_type(&ctx, "Invalid JSON plugin value"))
    }
}
