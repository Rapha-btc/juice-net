//! Node-side compatibility for persisted legacy parser-rule IDs.
//! Execution and parsing always use the unmodified current stacks-core VM.
use clarity::vm::{
    ast::{errors::ParseError, ContractAST},
    costs::CostTracker,
    types::QualifiedContractIdentifier,
    ClarityVersion,
};
use stacks_common::types::StacksEpochId;
pub type InterpreterResult<T> = Result<T, clarity::vm::errors::VmExecutionError>;
pub type CheckResult<T> = Result<T, clarity::vm::analysis::errors::StaticCheckError>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ASTRules {
    Typical = 0,
    PrecheckSize = 1,
}
impl ASTRules {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Typical),
            1 => Some(Self::PrecheckSize),
            _ => None,
        }
    }
}
pub fn build_ast_with_rules<T: CostTracker>(
    id: &QualifiedContractIdentifier,
    code: &str,
    tracker: &mut T,
    version: ClarityVersion,
    epoch: StacksEpochId,
    _legacy_rules: ASTRules,
) -> Result<ContractAST, ParseError> {
    clarity::vm::ast::build_ast(id, code, tracker, version, epoch)
}
pub fn slice_partialeq<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    a == b
}

#[cfg(test)]
pub fn values_for_legacy_call(values: Vec<clarity::vm::Value>) -> Vec<clarity::vm::Value> {
    values
}
