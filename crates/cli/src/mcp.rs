//! A local MCP server on stdin and stdout, for agents without a shell.

use crate::{args, commands, session::Session, watch};
use frameport_core::{
    BatchId, Cursor, Error, ErrorCode, JobId, Result,
    api::{AttemptLog, Capabilities, JobFilter, Request, Submitted, WatchRequest},
    event::Event,
    job::{Job, JobState},
    manifest::ValidationReport,
};
use rmcp::{
    Json, RoleServer, ServiceExt,
    handler::server::{tool::IntoCallToolResult, wrapper::Parameters},
    model::{CallToolResponse, CallToolResult},
    service::{RequestContext, ServerInitializeError},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::PathBuf;
use watch::{Observer, Outcome};

pub async fn serve(session: Session) -> Result<()> {
    let failed = |e: &dyn std::fmt::Display| Error::internal(format!("The MCP server stopped: {e}"));
    let server = match (Server { session }).serve(rmcp::transport::stdio()).await {
        Ok(server) => server,
        // The client left before it said anything.
        Err(ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
        Err(e) => return Err(failed(&e)),
    };
    server.waiting().await.map(drop).map_err(|e| failed(&e))
}

struct Server {
    session: Session,
}

/// Returned as `{"error": ...}` in a result that is marked as an error.
struct ToolError(Error);

impl From<Error> for ToolError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl IntoCallToolResult for ToolError {
    fn into_call_tool_result(self) -> std::result::Result<CallToolResponse, rmcp::ErrorData> {
        Ok(CallToolResult::structured_error(serde_json::json!({ "error": self.0 })).into())
    }
}

#[derive(Deserialize, JsonSchema)]
struct ValidateInput {
    /// Path of a shot or batch manifest. Prefer an absolute path.
    manifest_path: PathBuf,
    /// Worker name or ID, or `local`. Without it only offline checks run.
    worker: Option<String>,
    /// Destination directory, to find files that are in the way.
    output_directory: Option<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
struct SubmitInput {
    /// Path of a shot or batch manifest. Prefer an absolute path.
    manifest_path: PathBuf,
    /// Directory on this machine for the finished files. Prefer an absolute path.
    output_directory: PathBuf,
    /// Worker name or ID, or `local`.
    worker: Option<String>,
    /// Scope for `external_id`. Defaults to the manifest's directory.
    project: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct JobInput {
    job_id: JobId,
}

#[derive(Deserialize, JsonSchema)]
struct ListInput {
    batch_id: Option<BatchId>,
    /// The caller-chosen ID from the manifest.
    external_id: Option<String>,
    project: Option<String>,
    /// Empty for every state.
    #[serde(default)]
    states: Vec<JobState>,
    /// Newest jobs to return.
    #[serde(default = "default_limit")]
    limit: u32,
}

fn default_limit() -> u32 {
    50
}

#[derive(Serialize, JsonSchema)]
struct JobList {
    /// Oldest first.
    jobs: Vec<Job>,
}

#[derive(Deserialize, JsonSchema)]
struct WaitInput {
    /// Give either `job_id` or `batch_id`.
    job_id: Option<JobId>,
    batch_id: Option<BatchId>,
    /// The `cursor` of an earlier call that did not finish.
    after: Option<Cursor>,
    /// Keep this below the client's own tool time limit.
    #[serde(default = "default_wait")]
    #[schemars(range(min = 1))]
    timeout_seconds: u64,
}

/// Below the 60 second limit that some clients use.
fn default_wait() -> u64 {
    50
}

#[derive(Serialize, JsonSchema)]
struct WaitOutput {
    /// False when the time limit came first. The render continues.
    finished: bool,
    /// How the job or the whole batch ended.
    outcome: Option<Outcome>,
    /// Finished shots, with artifact paths or errors, and the batch summary.
    events: Vec<Event>,
    /// Pass as `after` to continue without repeated events. If it is null, the next call lists
    /// finished shots again.
    cursor: Option<Cursor>,
}

#[derive(Deserialize, JsonSchema)]
struct LogsInput {
    job_id: JobId,
    /// Defaults to every attempt.
    attempt: Option<u32>,
    /// Newest lines to return per attempt.
    #[serde(default = "default_lines")]
    tail_lines: usize,
}

fn default_lines() -> usize {
    200
}

#[derive(Serialize, JsonSchema)]
struct LogList {
    attempts: Vec<AttemptLog>,
}

impl Server {
    async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<Json<T>, ToolError> {
        Ok(Json(self.session.client().await?.call(request).await?))
    }
}

// The return types are spelled out because the macro reads the output schema
// from them.
#[tool_router]
impl Server {
    /// Show workers, renderers, encoders, extensions, permissions and profiles.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn capabilities(&self) -> Result<Json<Capabilities>, ToolError> {
        self.call(Request::Capabilities).await
    }

    /// Check a shot or batch manifest without rendering. `valid` says whether it can be submitted.
    /// `unverified` lists the checks that could not run.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn validate(
        &self,
        Parameters(input): Parameters<ValidateInput>,
    ) -> Result<Json<ValidationReport>, ToolError> {
        let ValidateInput { manifest_path: file, worker, output_directory: output } = input;
        Ok(Json(commands::validation(&self.session, args::Validate { file, worker, output }).await?))
    }

    /// Queue a shot or batch. The queue belongs to Frameport, so the render continues if this session ends.
    /// Submitting the same manifest again returns the existing jobs. Changed content under the same
    /// `external_id` is a conflict: choose a new ID.
    #[tool(annotations(destructive_hint = false, idempotent_hint = true, open_world_hint = false))]
    async fn submit(&self, Parameters(input): Parameters<SubmitInput>) -> Result<Json<Submitted>, ToolError> {
        let SubmitInput { manifest_path: file, output_directory: output, worker, project } = input;
        Ok(Json(commands::submission(&self.session, args::Submit { file, worker, output, project }).await?))
    }

    /// Show one job. Use `wait_for_job` to wait. Do not call this in a loop.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_job(
        &self,
        Parameters(JobInput { job_id }): Parameters<JobInput>,
    ) -> Result<Json<Job>, ToolError> {
        self.call(Request::JobsGet { job_id }).await
    }

    /// List jobs, filtered by batch, external ID, project or state.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn list_jobs(&self, Parameters(input): Parameters<ListInput>) -> Result<Json<JobList>, ToolError> {
        let ListInput { batch_id, external_id, project, states, limit } = input;
        let filter = JobFilter { batch_id, external_id, project, states, limit: Some(limit) };
        let Json(jobs) = self.call(Request::JobsList(filter)).await?;
        Ok(Json(JobList { jobs }))
    }

    /// Wait until a job or batch ends, or until the time limit. A completed event means its files are verified
    /// and ready to open. If `finished` is false, call again with `after` set to the returned `cursor`.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn wait_for_job(
        &self,
        Parameters(input): Parameters<WaitInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<WaitOutput>, ToolError> {
        if input.job_id.is_some() == input.batch_id.is_some() {
            return Err(Error::invalid("Give either job_id or batch_id.").into());
        }
        tokio::select! {
            waited = self.wait(input) => Ok(Json(waited?)),
            // Nobody reads this answer.
            () = context.ct.cancelled() => {
                let message = "The wait was cancelled. The render continues.";
                Err(Error::new(ErrorCode::Cancelled, frameport_core::Stage::Stream, message).into())
            }
        }
    }

    /// Ask for a job to stop. Returns before the worker confirms. Finished takes are kept.
    #[tool(annotations(destructive_hint = true, idempotent_hint = true, open_world_hint = false))]
    async fn cancel_job(
        &self,
        Parameters(JobInput { job_id }): Parameters<JobInput>,
    ) -> Result<Json<Job>, ToolError> {
        self.call(Request::JobsCancel { job_id }).await
    }

    /// Queue a new attempt of a failed or cancelled job with the same frozen inputs.
    #[tool(annotations(destructive_hint = false, open_world_hint = false))]
    async fn retry_job(
        &self,
        Parameters(JobInput { job_id }): Parameters<JobInput>,
    ) -> Result<Json<Job>, ToolError> {
        self.call(Request::JobsRetry { job_id }).await
    }

    /// Read the sanitized log of each attempt.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn job_logs(&self, Parameters(input): Parameters<LogsInput>) -> Result<Json<LogList>, ToolError> {
        let LogsInput { job_id, attempt, tail_lines } = input;
        let Json(mut attempts) = self.call::<Vec<AttemptLog>>(Request::JobsLogs { job_id, attempt }).await?;
        attempts.iter_mut().for_each(|log| keep_tail(log, tail_lines));
        Ok(Json(LogList { attempts }))
    }
}

impl Server {
    async fn wait(&self, input: WaitInput) -> Result<WaitOutput> {
        let deadline = watch::deadline(Some(input.timeout_seconds));
        let request = WatchRequest {
            job_id: input.job_id,
            batch_id: input.batch_id,
            after: input.after,
            terminal_only: true,
            progress: false,
        };
        let mut observer = Observer::open(&self.session, request).await?;
        let mut events = Vec::new();
        while let Some(event) = observer.next_before(deadline).await {
            match event {
                Ok(event) => events.push(event),
                Err(e) if e.code == ErrorCode::Timeout => {
                    let cursor = observer.cursor();
                    return Ok(WaitOutput { finished: false, outcome: None, events, cursor });
                }
                Err(e) => return Err(e),
            }
        }
        let (outcome, cursor) = (Some(observer.outcome()?), observer.cursor());
        Ok(WaitOutput { finished: true, outcome, events, cursor })
    }
}

fn keep_tail(log: &mut AttemptLog, lines: usize) {
    let start = log.text.trim_end().rmatch_indices('\n').nth(lines.saturating_sub(1)).map(|(i, _)| i + 1);
    if let Some(start) = start {
        log.text.drain(..start);
        log.truncated = true;
    }
}

#[tool_handler(
    name = "frameport",
    instructions = "Render Minecraft Flashback shots. Check capabilities, validate a manifest, submit it once, \
                    then use wait_for_job. Renders continue without this session."
)]
impl rmcp::ServerHandler for Server {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_keep_their_newest_lines() {
        let tail = |text: &str, lines| {
            let mut log = AttemptLog { attempt: 1, text: text.into(), truncated: false };
            keep_tail(&mut log, lines);
            (log.text, log.truncated)
        };
        assert_eq!(tail("a\nb\nc\n", 2), ("b\nc\n".into(), true));
        assert_eq!(tail("a\nb", 2), ("a\nb".into(), false));
    }
}
