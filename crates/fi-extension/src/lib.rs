// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What an extension can do in fi, and the extensions fi ships, one module each.

pub mod rtk;

use std::{fmt, pin::Pin};

use fi_core::{Call, Cancel, Outcome, ToolOutput, ToolSpec};

/// A function of an extension.
pub type Hook<I, O> = Box<dyn Fn(I) -> Pin<Box<dyn Future<Output = O> + Send>> + Send + Sync>;

/// A tool that an extension provides.
pub struct Tool {
    /// What the model is told about it.
    pub spec: ToolSpec,
    /// Runs a call of it. The prompt waits for it even when the user cancels, so it then ends what
    /// it started and returns at once.
    pub run: Hook<ToolCall, ToolOutput>,
}

/// What a tool of an extension gets.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// The call. Its input is a JSON object, and nothing has checked its fields.
    pub call: Call,
    /// Turns true when the user cancels.
    pub cancel: Cancel,
    /// The number of the session that calls.
    pub session: i64,
}

impl Tool {
    /// The tool of `spec`, whose calls `run` answers.
    pub fn new<F>(spec: ToolSpec, run: impl Fn(ToolCall) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = ToolOutput> + Send + 'static,
    {
        Self {
            spec,
            run: boxed(run),
        }
    }
}

impl fmt::Debug for Tool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Tool")
            .field("spec", &self.spec)
            .finish_non_exhaustive()
    }
}

/// The functions fi calls, each at one place. One that is `None` is not called.
#[derive(Default)]
pub struct Extension {
    /// What the user knows it by.
    pub name: &'static str,
    /// Changes the system prompt of a new session, before it is stored.
    pub system: Option<Hook<String, String>>,
    /// Changes what the user sent, before it is stored.
    pub input: Option<Hook<String, String>>,
    /// Changes a call before it runs, or refuses it and says why. The stored call stays that of
    /// the model.
    pub tool_call: Option<Hook<Call, Result<Call, String>>>,
    /// Changes an external command of a Nushell script before it runs.
    pub command: Option<Hook<String, String>>,
    /// Changes the output of a call, before it is stored.
    pub tool_result: Option<Hook<(Call, ToolOutput), ToolOutput>>,
    /// Learns how a prompt ended, or `None` when it failed.
    pub end: Option<Hook<Option<Outcome>, ()>>,
    /// The tools it adds to those of fi, or puts in their place.
    pub tools: Vec<Tool>,
}

impl fmt::Debug for Extension {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Extension")
            .field("name", &self.name)
            .field("system", &self.system.is_some())
            .field("input", &self.input.is_some())
            .field("tool_call", &self.tool_call.is_some())
            .field("command", &self.command.is_some())
            .field("tool_result", &self.tool_result.is_some())
            .field("end", &self.end.is_some())
            .field("tools", &self.tools)
            .finish()
    }
}

/// Makes a hook of an async function.
pub fn hook<I, O, F>(function: impl Fn(I) -> F + Send + Sync + 'static) -> Option<Hook<I, O>>
where
    F: Future<Output = O> + Send + 'static,
{
    Some(boxed(function))
}

fn boxed<I, O, F>(function: impl Fn(I) -> F + Send + Sync + 'static) -> Hook<I, O>
where
    F: Future<Output = O> + Send + 'static,
{
    Box::new(move |input| Box::pin(function(input)))
}

/// The extensions in use, in order. Each gets what the one before it returned.
#[derive(Debug, Default)]
pub struct Extensions(pub Vec<Extension>);

impl Extensions {
    /// Calls every `system`.
    pub async fn system(&self, mut prompt: String) -> String {
        for hook in self.0.iter().filter_map(|one| one.system.as_ref()) {
            prompt = hook(prompt).await;
        }
        prompt
    }

    /// Calls every `input`.
    pub async fn input(&self, mut text: String) -> String {
        for hook in self.0.iter().filter_map(|one| one.input.as_ref()) {
            text = hook(text).await;
        }
        text
    }

    /// Calls every `tool_call`, up to the first that refuses.
    ///
    /// # Errors
    ///
    /// The reason of the refusal.
    pub async fn tool_call(&self, mut call: Call) -> Result<Call, String> {
        for hook in self.0.iter().filter_map(|one| one.tool_call.as_ref()) {
            call = hook(call).await?;
        }
        Ok(call)
    }

    /// Calls every `command`.
    pub async fn command(&self, mut command: String) -> String {
        for hook in self.0.iter().filter_map(|one| one.command.as_ref()) {
            command = hook(command).await;
        }
        command
    }

    /// Calls every `tool_result`. `None` when there is none.
    pub async fn tool_result(&self, call: &Call, output: &ToolOutput) -> Option<ToolOutput> {
        let mut changed: Option<ToolOutput> = None;
        for hook in self.0.iter().filter_map(|one| one.tool_result.as_ref()) {
            let last = changed.unwrap_or_else(|| output.clone());
            changed = Some(hook((call.clone(), last)).await);
        }
        changed
    }

    /// Every tool, with the name of its extension.
    pub fn tools(&self) -> impl Iterator<Item = (&'static str, &Tool)> {
        self.0
            .iter()
            .flat_map(|one| one.tools.iter().map(|tool| (one.name, tool)))
    }

    /// The tool that runs the calls of `name`: the first with that name.
    #[must_use]
    pub fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools()
            .map(|(_, tool)| tool)
            .find(|tool| tool.spec.name == name)
    }

    /// Calls every `end`.
    pub async fn end(&self, outcome: Option<Outcome>) {
        for hook in self.0.iter().filter_map(|one| one.end.as_ref()) {
            hook(outcome).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use fi_core::{Call, CallId, Effect, Outcome, ToolOutput, ToolSpec};
    use serde_json::value::RawValue;

    use super::{Extension, Extensions, Tool, hook};

    fn call(name: &str) -> Call {
        Call {
            id: CallId::new("c"),
            name: name.to_owned(),
            input: RawValue::from_string("{}".to_owned()).unwrap(),
        }
    }

    fn adds(suffix: &'static str) -> Extension {
        Extension {
            input: hook(move |text: String| async move { text + suffix }),
            ..Extension::default()
        }
    }

    #[tokio::test]
    async fn each_extension_gets_what_the_one_before_returned() {
        let extensions = Extensions(vec![adds("1"), Extension::default(), adds("2")]);
        assert_eq!(extensions.input("a".to_owned()).await, "a12");

        let system = |suffix: &'static str| Extension {
            system: hook(move |prompt: String| async move { prompt + suffix }),
            ..Extension::default()
        };
        let extensions = Extensions(vec![system("1"), system("2")]);
        assert_eq!(extensions.system("a".to_owned()).await, "a12");

        // Fails what did not, and the other way round.
        let turns = || Extension {
            tool_result: hook(|(call, mut output): (Call, ToolOutput)| async move {
                assert_eq!(call.name, "nu");
                output.failed = !output.failed;
                output
            }),
            ..Extension::default()
        };
        let output = ToolOutput {
            content: Vec::new(),
            failed: false,
            effect: Effect::Ran,
        };
        for (extensions, failed) in [(vec![turns()], true), (vec![turns(), turns()], false)] {
            let extensions = Extensions(extensions);
            let changed = extensions.tool_result(&call("nu"), &output).await;
            assert_eq!(changed.unwrap().failed, failed);
        }
    }

    #[tokio::test]
    async fn every_extension_learns_the_end() {
        let ends: Arc<Mutex<Vec<Option<Outcome>>>> = Arc::default();
        let learns = || {
            let ends = Arc::clone(&ends);
            Extension {
                end: hook(move |outcome| {
                    ends.lock().unwrap().push(outcome);
                    async {}
                }),
                ..Extension::default()
            }
        };
        let extensions = Extensions(vec![learns(), learns()]);
        extensions.end(Some(Outcome::Done)).await;
        extensions.end(None).await;
        let done = Some(Outcome::Done);
        assert_eq!(*ends.lock().unwrap(), [done, done, None, None]);
    }

    /// The extension `name`, with a tool that says nothing.
    fn provides(name: &'static str, tool: &str) -> Extension {
        let spec = ToolSpec {
            name: tool.to_owned(),
            description: format!("of {name}"),
            input: RawValue::from_string("{}".to_owned()).unwrap(),
            deferred: false,
        };
        let run = |_| async {
            ToolOutput {
                content: Vec::new(),
                failed: false,
                effect: Effect::Ran,
            }
        };
        Extension {
            name,
            tools: vec![Tool::new(spec, run)],
            ..Extension::default()
        }
    }

    #[test]
    fn debug_says_which_hooks_and_tools_there_are() {
        let shown = format!("{:?}", adds("1"));
        assert!(shown.contains("system: false, input: true"), "{shown}");
        let shown = format!("{:?}", provides("a", "web"));
        assert!(shown.contains(r#"name: "web""#), "{shown}");
    }

    #[test]
    fn of_two_tools_with_the_same_name_the_first_runs() {
        let list = vec![
            provides("a", "x"),
            provides("b", "web"),
            provides("c", "web"),
        ];
        let extensions = Extensions(list);
        let owners: Vec<&str> = extensions.tools().map(|(owner, _)| owner).collect();
        assert_eq!(owners, ["a", "b", "c"]);
        assert_eq!(extensions.tool("web").unwrap().spec.description, "of b");
        assert!(extensions.tool("nu").is_none());
    }

    #[tokio::test]
    async fn without_a_hook_nothing_changes() {
        let extensions = Extensions(vec![Extension::default()]);
        assert_eq!(extensions.system("a".to_owned()).await, "a");
        assert_eq!(extensions.input("a".to_owned()).await, "a");
        assert_eq!(extensions.command("git log".to_owned()).await, "git log");
        assert_eq!(extensions.tool_call(call("nu")).await.unwrap().name, "nu");
        let output = ToolOutput {
            content: Vec::new(),
            failed: true,
            effect: Effect::Ran,
        };
        assert!(extensions.tool_result(&call("nu"), &output).await.is_none());
    }

    #[tokio::test]
    async fn a_refusal_stops_the_extensions_after_it() {
        let refuses = Extension {
            tool_call: hook(|_: Call| async { Err("no".to_owned()) }),
            ..Extension::default()
        };
        let never = Extension {
            tool_call: hook(|_: Call| async { Err("called after a refusal".to_owned()) }),
            ..Extension::default()
        };
        let answer = Extensions(vec![refuses, never]).tool_call(call("nu")).await;
        assert_eq!(answer.unwrap_err(), "no");
    }
}
