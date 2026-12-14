use super::{
    Api, App, Definition, MICROS_PER_UNIT, Pin, Quantity, READ, RELEASE, Record, Reply, Role,
    Written, body, decimal_micros, definition_key, path_key, read, released_definition, require,
    unavailable, within,
};
use axum::{
    Json,
    extract::{Path, Request, State},
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU128;

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlannedYield {
    planned_yield: String,
}

impl PlannedYield {
    fn millionths(&self) -> Option<u128> {
        decimal_micros(&self.planned_yield).filter(|n| (1..=MICROS_PER_UNIT).contains(n))
    }
}

pub(super) type YieldRecord = Record<PlannedYield, PlannedYield>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    target_output: Quantity,
}

#[derive(Serialize)]
pub(super) struct Requirement {
    definition_sku: String,
    definition_revision: String,
    planned_yield: String,
    target_output: Quantity,
    input: Pin,
    gross_input: Quantity,
    rounded_up: bool,
}

fn single_input(definition: &Definition) -> Option<&Pin> {
    let mut inputs = definition
        .materials
        .iter()
        .filter(|pin| pin.role == Role::Input);
    match (inputs.next(), inputs.next()) {
        (Some(input), None) => Some(input),
        _ => None,
    }
}

pub(super) async fn set_yield(
    State(app): State<App>,
    Path((sku, revision)): Path<(String, String)>,
    request: Request,
) -> Reply<Written<PlannedYield>> {
    require(&app, request.headers(), READ)?;
    let scope = require(&app, request.headers(), RELEASE)?;
    let (sku, revision) = path_key(&sku, &revision)?;
    let intent: PlannedYield = body(request).await?;
    if intent.millionths().is_none() {
        return Err(Api::invalid(
            "invalid_planned_yield",
            "Expected a canonical decimal greater than zero and at most one with up to six fractional digits",
        ));
    }
    within(async {
        let key = definition_key(scope, &sku, &revision);
        let definition = released_definition(&app.measured_runs, key.clone()).await?;
        if single_input(&definition).is_none() {
            return Err(Api::invalid(
                "unsupported_planned_yield",
                "A planned yield requires exactly one direct input",
            ));
        }
        let records = &app.measured_runs.planned_yields;
        if let Some(record) = read(records, key.clone()).await? {
            return record.replay(scope.actor, &intent);
        }
        super::insert(records, key, scope.actor, intent.clone(), intent).await
    })
    .await
}

pub(super) async fn preview(
    State(app): State<App>,
    Path((sku, revision)): Path<(String, String)>,
    request: Request,
) -> Reply<Json<Requirement>> {
    let scope = require(&app, request.headers(), READ)?;
    let (sku, revision) = path_key(&sku, &revision)?;
    let Target { target_output } = body(request).await?;
    let target = target_output
        .micros()
        .filter(|n| *n > 0)
        .ok_or_else(invalid_target)?;
    within(async {
        let key = definition_key(scope, &sku, &revision);
        let definition = released_definition(&app.measured_runs, key.clone()).await?;
        let planned = read(&app.measured_runs.planned_yields, key)
            .await?
            .ok_or_else(|| {
                Api::conflict(
                    "planned_yield_not_configured",
                    "No planned yield is configured for this released definition",
                )
            })?;
        let input = single_input(&definition).ok_or_else(unavailable)?;
        let good = definition
            .materials
            .iter()
            .find(|pin| pin.role == Role::GoodOutput)
            .ok_or_else(unavailable)?;
        if !target.is_multiple_of(stock_step(good)?) {
            return Err(invalid_target());
        }
        let yield_millionths = planned.view.millionths().ok_or_else(unavailable)?;
        let (gross_input, rounded_up) = round_gross(target, yield_millionths, stock_step(input)?)
            .ok_or_else(|| {
            Api::invalid(
                "gross_input_out_of_range",
                "Gross input after rounding exceeds the supported KG quantity range",
            )
        })?;
        Ok(Json(Requirement {
            definition_sku: sku,
            definition_revision: revision,
            planned_yield: planned.view.planned_yield,
            target_output,
            input: input.clone(),
            gross_input,
            rounded_up,
        }))
    })
    .await
}

fn stock_step(pin: &Pin) -> Reply<u128> {
    pin.stock_increment
        .micros()
        .filter(|n| *n > 0)
        .ok_or_else(unavailable)
}

fn invalid_target() -> Api {
    Api::invalid(
        "invalid_target_output",
        "Expected a positive KG target at the pinned good output increment",
    )
}

fn round_gross(target: u128, yield_millionths: u128, step: u128) -> Option<(Quantity, bool)> {
    // Divide by yield and input increment in one rational calculation, so a
    // fractional microunit can never round down before the ceiling.
    let numerator = target.checked_mul(MICROS_PER_UNIT)?;
    let denominator = NonZeroU128::new(yield_millionths.checked_mul(step)?)?.get();
    let gross = numerator.div_ceil(denominator).checked_mul(step)?;
    let whole = gross / MICROS_PER_UNIT;
    if whole >= 10_u128.pow(18) {
        return None;
    }
    let fraction = gross % MICROS_PER_UNIT;
    let value = if fraction == 0 {
        whole.to_string()
    } else {
        let decimal_places = format!("{fraction:06}");
        format!("{whole}.{}", decimal_places.trim_end_matches('0'))
    };
    Some((
        Quantity {
            value,
            unit: "KG".into(),
        },
        !numerator.is_multiple_of(denominator),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceilings_use_the_exact_rational_and_respect_the_quantity_range() {
        let cases = [
            ("70", 700_000, "0.125", "100", false),
            ("71", 700_000, "0.125", "101.5", true),
            ("0.000001", 999_999, "0.000001", "0.000002", true),
            (
                "999999999999999999.999999",
                1_000_000,
                "0.000001",
                "999999999999999999.999999",
                false,
            ),
        ];
        for (target, rate, step, expected, rounded) in cases {
            let (quantity, rounded_up) = round_gross(
                decimal_micros(target).unwrap(),
                rate,
                decimal_micros(step).unwrap(),
            )
            .unwrap();
            assert_eq!(quantity.value, expected);
            assert_eq!(rounded_up, rounded);
        }
        let max = decimal_micros("999999999999999999.999999").unwrap();
        assert!(round_gross(max, 1_000_000, MICROS_PER_UNIT).is_none());
        assert!(round_gross(max, 1, 1).is_none());
    }
}
