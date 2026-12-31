// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tools of a session as the model meets them: with what the extensions change.

use fi_core::{Call, Cancel, ToolOutput, ToolSpec, Tools};
use fi_extension::Extensions;

use crate::toolbox::{CANCELLED, cancelled, refused};

/// `tools`, whose calls and results go through `extensions`.
#[derive(Debug)]
pub struct Extended<'a, T> {
    /// What runs the calls.
    pub tools: &'a T,
    /// What changes them.
    pub extensions: &'a Extensions,
}

impl<T: Tools + Sync> Tools for Extended<'_, T> {
    fn specs(&self) -> &[ToolSpec] {
        self.tools.specs()
    }

    async fn run(&self, call: &Call, cancel: &Cancel) -> ToolOutput {
        let changed = tokio::select! {
            biased;
            () = cancelled(cancel) => return refused(CANCELLED.to_owned()),
            changed = self.extensions.tool_call(call.clone()) => changed,
        };
        let call = match changed {
            Ok(call) => call,
            Err(reason) => return refused(reason),
        };
        let output = self.tools.run(&call, cancel).await;
        // The tool did run, so a cancel keeps what it gave.
        let changed = tokio::select! {
            biased;
            () = cancelled(cancel) => None,
            changed = self.extensions.tool_result(&call, &output) => changed,
        };
        let effect = output.effect;
        changed.map_or(output, |changed| ToolOutput { effect, ..changed })
    }

    fn seen(&self, call: &Call, output: &ToolOutput) {
        self.tools.seen(call, output);
    }
}

#[cfg(test)]
mod tests {
    use std::{future, time::Duration};

    use fi_core::{Call, CallId, Cancel, Content, Effect, ToolOutput, ToolSpec, Tools};
    use fi_extension::{Extension, Extensions, hook};
    use serde_json::value::RawValue;
    use tokio::{sync::watch, time};

    use super::Extended;
    use crate::toolbox::{refused, reply};

    /// Answers with the name of the call.
    struct Echo(Vec<ToolSpec>);

    impl Tools for Echo {
        fn specs(&self) -> &[ToolSpec] {
            &self.0
        }

        fn run(&self, call: &Call, _: &Cancel) -> impl Future<Output = ToolOutput> + Send {
            future::ready(reply(call.name.clone(), false))
        }
    }

    /// The text of a call of `a` that goes through `extension`, and whether it failed. The user
    /// cancels after a moment.
    async fn run(extension: Extension) -> (String, bool, Effect) {
        let extensions = Extensions(vec![extension]);
        let tools = Extended {
            tools: &Echo(Vec::new()),
            extensions: &extensions,
        };
        let call = Call {
            id: CallId::new("c"),
            name: "a".to_owned(),
            input: RawValue::from_string("{}".to_owned()).unwrap(),
        };
        let (sender, cancel) = watch::channel(false);
        let cancels = async {
            time::sleep(Duration::from_millis(50)).await;
            sender.send_replace(true);
            future::pending().await
        };
        let output = tokio::select! {
            output = tools.run(&call, &cancel) => output,
            output = cancels => output,
        };
        let [Content::Text(ref text)] = output.content[..] else {
            panic!("not one text: {:?}", output.content);
        };
        (text.clone(), output.failed, output.effect)
    }

    #[test]
    fn the_tools_are_those_it_wraps() {
        let specs = crate::tools(&Extensions::default()).unwrap().specs;
        let tools = Extended {
            tools: &Echo(specs.clone()),
            extensions: &Extensions::default(),
        };
        assert_eq!(tools.specs().len(), specs.len());
        assert!(!specs.is_empty());
    }

    #[tokio::test]
    async fn a_call_and_its_output_are_changed() {
        let extension = Extension {
            tool_call: hook(|call: Call| async {
                Ok(Call {
                    name: "b".to_owned(),
                    ..call
                })
            }),
            tool_result: hook(|(call, output): (Call, ToolOutput)| async move {
                refused(format!("{} {:?}", call.name, output.content))
            }),
            ..Extension::default()
        };
        // The effect is the tool's, not what an extension says.
        let said = r#"b [Text("b")]"#.to_owned();
        assert_eq!(run(extension).await, (said, true, Effect::Ran));
    }

    #[tokio::test]
    async fn a_refused_call_does_not_run() {
        let extension = Extension {
            tool_call: hook(|_: Call| async { Err("not today".to_owned()) }),
            ..Extension::default()
        };
        let refused = ("not today".to_owned(), true, Effect::Refused);
        assert_eq!(run(extension).await, refused);
    }

    #[tokio::test]
    async fn a_cancel_stops_the_wait_for_an_extension() {
        let before = Extension {
            tool_call: hook(|_: Call| future::pending()),
            ..Extension::default()
        };
        let cancelled = ("cancelled by user".to_owned(), true, Effect::Refused);
        assert_eq!(run(before).await, cancelled);
        // The call ran, so its own output is kept.
        let after = Extension {
            tool_result: hook(|_: (Call, ToolOutput)| future::pending()),
            ..Extension::default()
        };
        assert_eq!(run(after).await, ("a".to_owned(), false, Effect::Ran));
    }
}
