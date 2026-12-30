// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi models`.

use std::{
    array, iter,
    time::{Duration, SystemTime},
};

use fi_core::{Catalog, Money};
use fi_store::{ListedModel, Store};

use crate::{FiError, explain, print_answer};

/// Asks `provider` for its models, stores them and prints them. Without an answer, prints the
/// stored ones and says how old they are.
pub(crate) async fn list<C: Catalog>(store: &Store, provider: &C) -> Result<(), FiError>
where
    FiError: From<C::Error>,
{
    let failed: Option<C::Error> = match provider.models().await {
        Ok(models) => {
            store.set_models(C::NAME, &models)?;
            None
        }
        Err(error) => Some(error),
    };
    let models = store.models(C::NAME)?;
    if let Some(error) = failed {
        let Some(first) = models.first() else {
            return Err(error.into());
        };
        explain("warning", &error);
        let since = SystemTime::now()
            .duration_since(first.fetched_at)
            .unwrap_or_default();
        eprintln!("this is the stored list, from {} ago", age(since));
    }
    print_answer(&table(&models))
}

/// How long `since` is, in the largest unit of which it has one.
fn age(since: Duration) -> String {
    let seconds = since.as_secs();
    let (count, unit) = match seconds {
        86_400.. => (seconds / 86_400, "day"),
        3600.. => (seconds / 3600, "hour"),
        _ => (seconds / 60, "minute"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

/// The models under a line of titles, in columns. A price is for a million tokens of a short
/// prompt, and `?` is what is not known.
fn table(models: &[ListedModel]) -> String {
    let titles = ["name", "id", "context", "input", "output", "retires"].map(str::to_owned);
    let rows: Vec<[String; 6]> = iter::once(titles).chain(models.iter().map(row)).collect();
    let widths: [usize; 6] = array::from_fn(|column| {
        let cells = rows.iter().filter_map(|row| row.get(column));
        cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
    });
    rows.iter()
        .map(|row| {
            let cells = row.iter().zip(widths);
            let line = cells.fold(String::new(), |line, (cell, width)| {
                line + &format!("{cell:<width$}  ")
            });
            line.trim_end().to_owned() + "\n"
        })
        .collect()
}

/// The cells of one model.
pub(crate) fn row(model: &ListedModel) -> [String; 6] {
    let unknown = || "?".to_owned();
    let context = model.context_window.map_or_else(unknown, |tokens| {
        if tokens >= 1_000_000 && tokens % 1_000_000 == 0 {
            format!("{}M", tokens / 1_000_000)
        } else {
            format!("{}k", tokens / 1000)
        }
    });
    let (input, output) = model.price.map_or_else(
        || (unknown(), unknown()),
        |(input, output)| (Money(input).to_string(), Money(output).to_string()),
    );
    let retires = model.retires.clone().unwrap_or_default();
    [
        model.name.clone(),
        model.id.clone(),
        context,
        input,
        output,
        retires,
    ]
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use fi_store::ListedModel;

    use super::{age, table};

    #[test]
    fn an_age_is_in_its_largest_unit() {
        for (seconds, said) in [
            (59, "0 minutes"),
            (60, "1 minute"),
            (3599, "59 minutes"),
            (3600, "1 hour"),
            (86_399, "23 hours"),
            (86_400, "1 day"),
            (200_000, "2 days"),
        ] {
            assert_eq!(age(Duration::from_secs(seconds)), said);
        }
    }

    #[test]
    fn a_table_has_a_line_for_each_model() {
        let model = |id: &str, context_window, price, retires: Option<&str>| ListedModel {
            id: id.to_owned(),
            name: id.to_uppercase(),
            context_window,
            retires: retires.map(str::to_owned),
            price,
            fetched_at: SystemTime::UNIX_EPOCH,
            details: serde_json::value::RawValue::NULL.to_owned(),
        };
        let models = [
            model(
                "large",
                Some(1_000_000),
                Some((5_000_000, 25_000_000)),
                Some("2027-01-01"),
            ),
            model("small", Some(200_000), Some((100_000, 500_000)), None),
            model("odd", Some(1_500_000), None, None),
            model("new", None, None, None),
        ];
        assert_eq!(
            table(&models),
            "\
name   id     context  input  output  retires
LARGE  large  1M       $5.00  $25.00  2027-01-01
SMALL  small  200k     $0.10  $0.50
ODD    odd    1500k    ?      ?
NEW    new    ?        ?      ?
"
        );
    }
}
