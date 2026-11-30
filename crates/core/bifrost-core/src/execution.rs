//! Explicit selection of how guest code runs, validated before execution starts.

use std::collections::BTreeMap;
use std::fmt;

/// A way to run guest code. Each is a separate capability that a build may omit.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ExecutionStrategy {
    Interpreter,
    Jit,
    /// Code compiled ahead of time, before the guest runs.
    Aot,
    /// Guest code running directly on a compatible host.
    Native,
}

/// What to do when the first strategy in a policy cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FallbackPolicy {
    /// The first strategy must be available. Execution never switches strategies.
    Forbid,
    /// Use the first available strategy, and keep later available ones for code the primary
    /// strategy cannot run, such as code generated at run time for an AOT build.
    NextAvailable,
}

/// An ordered preference of strategies and a fallback rule.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionPolicy {
    order: Vec<ExecutionStrategy>,
    fallback: FallbackPolicy,
}

/// Whether each strategy can run on this build, host and guest. Unlisted strategies are
/// unavailable.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StrategyAvailability(BTreeMap<ExecutionStrategy, Result<(), &'static str>>);

/// The strategies a validated policy uses, in the order execution tries them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionPlan {
    pub primary: ExecutionStrategy,
    pub fallbacks: Vec<ExecutionStrategy>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PolicyError {
    Empty,
    Duplicate(ExecutionStrategy),
    /// The required strategy is unavailable, with the reason.
    Unavailable(ExecutionStrategy, &'static str),
    /// No strategy in the policy is available.
    NoneAvailable,
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("an execution policy needs at least one strategy"),
            Self::Duplicate(strategy) => write!(f, "{strategy:?} appears twice in the policy"),
            Self::Unavailable(strategy, reason) => {
                write!(f, "{strategy:?} is unavailable: {reason}")
            }
            Self::NoneAvailable => f.write_str("no strategy in the execution policy is available"),
        }
    }
}

impl std::error::Error for PolicyError {}

impl ExecutionPolicy {
    pub fn new(
        order: Vec<ExecutionStrategy>,
        fallback: FallbackPolicy,
    ) -> Result<Self, PolicyError> {
        if order.is_empty() {
            return Err(PolicyError::Empty);
        }
        for (index, strategy) in order.iter().enumerate() {
            if order[..index].contains(strategy) {
                return Err(PolicyError::Duplicate(*strategy));
            }
        }
        Ok(Self { order, fallback })
    }

    /// A policy that allows only `strategy`.
    pub fn only(strategy: ExecutionStrategy) -> Self {
        Self {
            order: vec![strategy],
            fallback: FallbackPolicy::Forbid,
        }
    }

    pub fn order(&self) -> &[ExecutionStrategy] {
        &self.order
    }

    pub const fn fallback(&self) -> FallbackPolicy {
        self.fallback
    }

    /// Resolves the policy without changing its meaning. A forbidden fallback with an
    /// unavailable first strategy is an error rather than a different strategy.
    pub fn resolve(
        &self,
        availability: &StrategyAvailability,
    ) -> Result<ExecutionPlan, PolicyError> {
        match self.fallback {
            FallbackPolicy::Forbid => {
                let primary = self.order[0];
                availability
                    .check(primary)
                    .map_err(|reason| PolicyError::Unavailable(primary, reason))?;
                Ok(ExecutionPlan {
                    primary,
                    fallbacks: Vec::new(),
                })
            }
            FallbackPolicy::NextAvailable => {
                let mut available = self
                    .order
                    .iter()
                    .copied()
                    .filter(|&strategy| availability.check(strategy).is_ok());
                let primary = available.next().ok_or(PolicyError::NoneAvailable)?;
                Ok(ExecutionPlan {
                    primary,
                    fallbacks: available.collect(),
                })
            }
        }
    }
}

impl From<crate::ExecMode> for ExecutionPolicy {
    /// The policy that each legacy execution mode requests.
    fn from(mode: crate::ExecMode) -> Self {
        use ExecutionStrategy::{Interpreter, Jit, Native};
        match mode {
            crate::ExecMode::Interpreter => Self::only(Interpreter),
            crate::ExecMode::Jit => Self::only(Jit),
            crate::ExecMode::Native => Self::only(Native),
            crate::ExecMode::Auto => Self {
                order: vec![Native, Jit, Interpreter],
                fallback: FallbackPolicy::NextAvailable,
            },
        }
    }
}

impl StrategyAvailability {
    pub fn available(&mut self, strategy: ExecutionStrategy) -> &mut Self {
        self.0.insert(strategy, Ok(()));
        self
    }

    pub fn unavailable(&mut self, strategy: ExecutionStrategy, reason: &'static str) -> &mut Self {
        self.0.insert(strategy, Err(reason));
        self
    }

    pub fn check(&self, strategy: ExecutionStrategy) -> Result<(), &'static str> {
        self.0
            .get(&strategy)
            .copied()
            .unwrap_or(Err("not provided by this build"))
    }
}

#[cfg(test)]
mod tests {
    use super::ExecutionStrategy::{Aot, Interpreter, Jit, Native};
    use super::*;

    fn interpreter_only() -> StrategyAvailability {
        let mut availability = StrategyAvailability::default();
        availability
            .available(Interpreter)
            .unavailable(Jit, "host forbids executable memory");
        availability
    }

    #[test]
    fn forbidden_fallback_rejects_an_unavailable_first_strategy() {
        let policy = ExecutionPolicy::new(vec![Jit, Interpreter], FallbackPolicy::Forbid).unwrap();
        assert_eq!(
            policy.resolve(&interpreter_only()),
            Err(PolicyError::Unavailable(
                Jit,
                "host forbids executable memory"
            ))
        );
        assert_eq!(
            ExecutionPolicy::only(Aot).resolve(&interpreter_only()),
            Err(PolicyError::Unavailable(Aot, "not provided by this build"))
        );
    }

    #[test]
    fn allowed_fallback_keeps_the_available_order() {
        let mut availability = interpreter_only();
        availability.available(Aot);
        let policy =
            ExecutionPolicy::new(vec![Aot, Jit, Interpreter], FallbackPolicy::NextAvailable)
                .unwrap();
        assert_eq!(
            policy.resolve(&availability),
            Ok(ExecutionPlan {
                primary: Aot,
                fallbacks: vec![Interpreter],
            })
        );
        assert_eq!(
            ExecutionPolicy::new(vec![Native], FallbackPolicy::NextAvailable)
                .unwrap()
                .resolve(&availability),
            Err(PolicyError::NoneAvailable)
        );
    }

    #[test]
    fn policies_need_distinct_strategies() {
        assert_eq!(
            ExecutionPolicy::new(Vec::new(), FallbackPolicy::Forbid),
            Err(PolicyError::Empty)
        );
        assert_eq!(
            ExecutionPolicy::new(vec![Jit, Jit], FallbackPolicy::Forbid),
            Err(PolicyError::Duplicate(Jit))
        );
        let auto = ExecutionPolicy::from(crate::ExecMode::Auto);
        assert_eq!(auto.order(), &[Native, Jit, Interpreter]);
        assert_eq!(
            auto.resolve(&interpreter_only()).unwrap().primary,
            Interpreter
        );
    }
}
