//! Decodes A64 system instructions, barriers, special registers and pointer authentication.

use super::*;

/// Returns `None` when the word belongs to another instruction class.
pub(super) fn decode(word: u32) -> Option<Operation> {
    let dst = reg(word, false);
    if word == 0xd503_201f {
        return Some(Operation::Nop);
    }
    if word & 0xffff_f0ff == 0xd503_30bf {
        return Some(Operation::Fence); // DMB, modeled as a full fence.
    }
    if matches!(word, 0xd503_3b9f | 0xd503_3f9f) {
        // DSB ISH and SY. Guest memory accesses complete synchronously in this profile.
        return Some(Operation::Fence);
    }
    if word == 0xd503_3fdf {
        return Some(Operation::InstructionSyncBarrier);
    }
    if word & 0xffe0_001f == 0xd400_0001 {
        return Some(Operation::SupervisorCall {
            immediate: ((word >> 5) & 0xffff) as u16,
        });
    }
    if let Some(operation) = pointer_auth(word) {
        return Some(Operation::PointerAuth(operation));
    }
    match word & !31 {
        0xd53b_4400 | 0xd53b_4420 | 0xd51b_4400 | 0xd51b_4420 => {
            return Some(Operation::FloatSystemRegister {
                reg: dst,
                status: word & 32 != 0,
                read: word & (1 << 21) != 0,
            });
        }
        kind @ (0xd53b_e000 | 0xd53b_e020 | 0xd53b_e040) => {
            let register = match kind {
                0xd53b_e000 => Arm64CounterRegister::Frequency,
                0xd53b_e020 => Arm64CounterRegister::PhysicalCount,
                _ => Arm64CounterRegister::VirtualCount,
            };
            return Some(Operation::ReadCounter {
                register,
                rt: (word & 31) as u8,
            });
        }
        kind @ (0xd53b_d040 | 0xd53b_d060) => {
            return Some(Operation::ReadThreadPointer {
                dst: reg(word, false),
                read_only: kind == 0xd53b_d060,
            });
        }
        0xd51b_d040 => {
            return Some(Operation::WriteThreadPointer {
                src: reg(word, false),
            });
        }
        0xd51b_d060 => return Some(Operation::Undefined),
        _ => {}
    }
    None
}

pub(super) fn pointer_auth(word: u32) -> Option<Arm64PointerAuth> {
    use Arm64PointerAction::{Authenticate, AuthenticateReturn, Sign, Strip};
    use Arm64PointerKey::{DataA, DataB, InstructionA, InstructionB};
    use Arm64PointerModifier::{Register, StackPointer, Zero};

    let (action, key) = match word {
        0xd503_233f => (Sign, InstructionA),
        0xd503_237f => (Sign, InstructionB),
        0xd503_23bf => (Authenticate, InstructionA),
        0xd503_23ff => (Authenticate, InstructionB),
        0xd503_20ff => (Strip, InstructionA), // XPACLRI
        0xd65f_0bff => (AuthenticateReturn, InstructionA),
        0xd65f_0fff => (AuthenticateReturn, InstructionB),
        _ if matches!(word & !31, 0xdac1_43e0 | 0xdac1_47e0) => {
            return Some(Arm64PointerAuth {
                action: Strip,
                // The key identifies the address class for strip operations.
                key: if word & (1 << 10) == 0 {
                    InstructionA
                } else {
                    DataA
                },
                pointer_register: (word & 31) as u8,
                modifier: Zero,
            });
        }
        _ if word & 0xffff_c000 == 0xdac1_0000 => {
            let pointer_register = (word & 31) as u8;
            let modifier_reg = ((word >> 5) & 31) as u8;
            let modifier = if word & (1 << 13) != 0 {
                if modifier_reg != 31 {
                    return None;
                }
                Zero
            } else if modifier_reg == 31 {
                StackPointer
            } else {
                Register(modifier_reg)
            };
            let action = if word & (1 << 12) == 0 {
                Sign
            } else {
                Authenticate
            };
            let key = [InstructionA, InstructionB, DataA, DataB][((word >> 10) & 3) as usize];
            return Some(Arm64PointerAuth {
                action,
                key,
                pointer_register,
                modifier,
            });
        }
        _ => return None,
    };
    Some(Arm64PointerAuth {
        action,
        key,
        pointer_register: 30,
        modifier: if action == Strip { Zero } else { StackPointer },
    })
}
