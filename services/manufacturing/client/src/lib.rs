//! Scoped Rust client for Manufacturing BOM structure, requirements and production runs.

mod authoring;
mod client;
mod error;
mod measured_run;
mod preview;
mod production_run;
mod read;
mod stock_run;
mod values;

pub use authoring::*;
pub use client::{AsyncClient, Client, MAX_RESPONSE_BYTES, Method, Request};
pub use erp4us_owner_http::{AsyncScopedTransport, Response, Scope, ScopedTransport};
pub use error::{Error, InputError, Issue, Problem, ProblemCode, Severity};
pub use measured_run::{
    KgQuantity, MeasuredDefinition, MeasuredItem, MeasuredMaterialActual, MeasuredMaterialPin,
    MeasuredMaterialRole, MeasuredRequirement, MeasuredRunActuals, MeasuredRunCompletion,
    Measurement, PlannedYield, ReleaseMeasuredDefinition,
};
pub use preview::{
    GROSS_REQUIREMENTS_PATH, GrossMaterial, GrossNode, GrossRequirements, GrossRequirementsDemand,
};
pub use production_run::{
    MeasuredPieces, ProductionRun, ProductionRunError, ProductionRunInput, ProductionRunKey,
    RecordProductionRunCompletion, RecordedProductionRunCompletion, ReleaseProductionRun,
    ReleasedProductionRun, RunConflict, RunWriteOutcome,
};
pub use read::*;
pub use stock_run::{StockRunActuals, StockRunCompletion, StockRunInput, StockRunUnitRolePin};
pub use values::{Unit, WholeEa};
