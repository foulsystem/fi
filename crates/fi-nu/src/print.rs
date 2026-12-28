// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `print`, which Nushell keeps in a crate that fi does not use.

use nu_engine::CallExt as _;
use nu_protocol::{
    Category, OutDest, PipelineData, ShellError, Signature, SyntaxShape, Type, Value,
    engine::{Call, Command, EngineState, Stack},
    shell_error::generic::GenericError,
};

use crate::render;

#[derive(Clone)]
pub(crate) struct Print;

impl Command for Print {
    fn name(&self) -> &'static str {
        "print"
    }

    fn description(&self) -> &'static str {
        "Write values to the output."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .rest("values", SyntaxShape::Any, "What to write.")
            .switch("no-newline", "Write no newline.", Some('n'))
            .switch("stderr", "Accepted, without effect.", Some('e'))
            .switch("raw", "Accepted, without effect.", Some('r'))
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (Type::Any, Type::Nothing),
            ])
            .allow_variants_without_examples(true)
            .category(Category::Strings)
    }

    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let mut values: Vec<Value> = call.rest(engine, stack, 0)?;
        if values.is_empty() {
            values.push(input.into_value(call.head)?);
        }
        let newline = !call.has_flag(engine, stack, "no-newline")?;
        // Not `stack.stdout()`: inside `catch` and closures, it is not the log.
        let OutDest::File(ref log) = *stack.stderr() else {
            return Err(ShellError::Generic(GenericError::new(
                "print cannot write here",
                "its output is redirected",
                call.head,
            )));
        };
        for value in values {
            render::write(engine, value, log, newline)?;
        }
        Ok(PipelineData::empty())
    }
}
