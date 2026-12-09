use crate::{MachineCode, lower};
use bifrost_core::{
    AccessKind, CpuState, FaultClass, GuestAddress, GuestFault, GuestIsa, GuestMemory, GuestThread,
    GuestThreadId, MemoryError,
};
use bifrost_host::jit::{ExecutableImage, JitMemoryManager};
use bifrost_ir::{CodeSpan, HelperFailure, HelperId, NoHelpers, StateHelpers};
use std::{
    any::Any,
    ffi::c_void,
    fmt, io,
    mem::offset_of,
    num::NonZeroU8,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
};

#[repr(C)]
struct Frame {
    general: [u64; 32],
    flags: u64,
    next_pc: u64,
    detail: u64,
    helper_value: u64,
    helper_high: u64,
    tpidr: u64,
    tpidrro: u64,
    vectors: u64,
    helper_vectors: [u8; 32],
    fpcr: u64,
    fpsr: u64,
    fault_pc: u64,
    deadline: u64,
}

const _: () = {
    assert!(offset_of!(Frame, flags) == lower::FLAGS as usize);
    assert!(offset_of!(Frame, next_pc) == lower::NEXT_PC as usize);
    assert!(offset_of!(Frame, detail) == lower::FAULT_DETAIL as usize);
    assert!(offset_of!(Frame, helper_value) == lower::HELPER_VALUE as usize);
    assert!(offset_of!(Frame, helper_high) == lower::HELPER_HIGH as usize);
    assert!(offset_of!(Frame, tpidr) == lower::TPIDR as usize);
    assert!(offset_of!(Frame, tpidrro) == lower::TPIDRRO as usize);
    assert!(offset_of!(Frame, vectors) == lower::VECTOR_REGISTERS as usize);
    assert!(offset_of!(Frame, helper_vectors) == lower::HELPER_VECTORS as usize);
    assert!(offset_of!(Frame, fpcr) == lower::FPCR as usize);
    assert!(offset_of!(Frame, fpsr) == lower::FPSR as usize);
    assert!(offset_of!(Frame, fault_pc) == lower::FAULT_PC as usize);
    assert!(offset_of!(Frame, deadline) == lower::DEADLINE as usize);
};

impl Frame {
    fn new(pc: GuestAddress) -> Self {
        Self {
            general: [0; 32],
            flags: 0,
            next_pc: pc.0,
            detail: 0,
            helper_value: 0,
            helper_high: 0,
            tpidr: 0,
            tpidrro: 0,
            vectors: 0,
            helper_vectors: [0; 32],
            fpcr: 0,
            fpsr: 0,
            fault_pc: pc.0,
            deadline: u64::MAX,
        }
    }

    /// Copies the modeled registers in. ARM64 vectors stay in `cpu`, addressed by the frame.
    fn load(&mut self, cpu: &mut CpuState) -> Result<(), ExecutionError> {
        match cpu {
            CpuState::X86_64(state) => {
                self.general[..16].copy_from_slice(&state.gpr);
                self.flags = state.rflags;
            }
            CpuState::Custom(state) => {
                // Compiled blocks address only frame-sized registers in the first slots.
                for (slot, (spec, &bits)) in self
                    .general
                    .iter_mut()
                    .zip(state.layout().registers().iter().zip(state.registers()))
                {
                    if spec.bits <= 64 {
                        *slot = bits as u64;
                    }
                }
            }
            CpuState::AArch64(state) => {
                self.general[..31].copy_from_slice(&state.x);
                self.general[31] = state.sp.0;
                self.flags = u64::from(state.nzcv);
                self.tpidr = state.tpidr_el0.0;
                self.tpidrro = state.tpidrro_el0.0;
                self.vectors = state.v.as_mut_ptr() as usize as u64;
                self.fpcr = u64::from(state.fpcr);
                self.fpsr = u64::from(state.fpsr);
            }
            _ => return Err(ExecutionError::WrongGuestIsa),
        }
        Ok(())
    }

    /// Copies the modeled registers back out, except the read-only thread pointer.
    fn store(&self, cpu: &mut CpuState) {
        match cpu {
            CpuState::X86_64(state) => {
                state.gpr.copy_from_slice(&self.general[..16]);
                state.rflags = self.flags;
            }
            CpuState::Custom(state) => {
                let count = state.registers().len().min(self.general.len());
                for index in 0..count as u16 {
                    let fits = state.layout().get(index).is_some_and(|spec| {
                        spec.bits <= 64 && spec.kind != bifrost_core::RegisterKind::Vector
                    });
                    if fits {
                        // The state keeps the declared width of each register.
                        state.set(index, u128::from(self.general[usize::from(index)]));
                    }
                }
            }
            CpuState::AArch64(state) => {
                state.x.copy_from_slice(&self.general[..31]);
                state.sp = GuestAddress(self.general[31]);
                state.nzcv = self.flags as u32;
                state.tpidr_el0 = GuestAddress(self.tpidr);
                state.fpcr = self.fpcr as u32;
                state.fpsr = self.fpsr as u32;
            }
            _ => {}
        }
    }
}

type Helper = unsafe extern "C" fn(*mut Frame, *mut c_void, u64, u64, u32) -> u32;
type Entry = unsafe extern "C" fn(*mut Frame, *mut c_void, Helper) -> u32;

pub struct PublishedBlock<Image> {
    image: Image,
    guest: CodeSpan,
    guest_isa: GuestIsa,
    pcs: Box<[GuestAddress]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BlockExit {
    Dispatch(GuestAddress),
    Fault(GuestFault),
    /// The block requested a runtime service. The thread PC is `pc`.
    Service {
        pc: GuestAddress,
        code: u32,
        data: u64,
    },
    /// An `Op::ExitIf` ended the block after the instruction at `pc` retired; the thread PC
    /// is `next`.
    SideExit {
        pc: GuestAddress,
        next: GuestAddress,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ExecutionError {
    WrongGuestIsa,
    WrongGuestPc {
        expected: GuestAddress,
        actual: GuestAddress,
    },
    Memory(MemoryError),
    InvalidExit,
    Helper {
        pc: GuestAddress,
        failure: HelperFailure,
    },
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongGuestIsa => f.write_str("guest ISA does not match the compiled block"),
            Self::WrongGuestPc { expected, actual } => write!(
                f,
                "JIT block at {:#x} cannot run at {:#x}",
                expected.0, actual.0
            ),
            Self::Memory(error) => error.fmt(f),
            Self::InvalidExit => f.write_str("invalid machine-code exit"),
            Self::Helper { pc, failure } => write!(f, "{failure} at guest PC {:#x}", pc.0),
        }
    }
}
impl std::error::Error for ExecutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory(error) => Some(error),
            Self::Helper { failure, .. } => Some(failure),
            _ => None,
        }
    }
}

impl MachineCode {
    pub fn publish<M: JitMemoryManager>(
        &self,
        manager: &M,
    ) -> io::Result<PublishedBlock<M::Image>> {
        Ok(PublishedBlock {
            image: manager.publish(&self.bytes)?,
            guest: self.guest,
            guest_isa: self.guest_isa,
            pcs: self.pcs.clone().into_boxed_slice(),
        })
    }
}

impl<Image: ExecutableImage> PublishedBlock<Image> {
    /// The guest PCs of the block's instructions in execution order.
    pub fn guest_pcs(&self) -> &[GuestAddress] {
        &self.pcs
    }

    /// Enters only code emitted by this crate, supplying a live frame and runtime helper.
    /// `Op::Helper` operations fail with [`ExecutionError::Helper`].
    pub fn run(
        &self,
        thread: &mut GuestThread,
        memory: &mut dyn GuestMemory,
    ) -> Result<BlockExit, ExecutionError> {
        self.run_with_helpers(thread, memory, &NoHelpers)
    }

    /// Like [`PublishedBlock::run`], resolving `Op::Helper` operations through `helpers`.
    ///
    /// On a fault, service request or helper failure, the thread PC is the PC of the guest
    /// instruction that stopped the block, and the effects of earlier instructions remain.
    pub fn run_with_helpers(
        &self,
        thread: &mut GuestThread,
        memory: &mut dyn GuestMemory,
        helpers: &dyn StateHelpers,
    ) -> Result<BlockExit, ExecutionError> {
        let mut deadline = u64::MAX;
        self.run_with_deadline(thread, memory, helpers, &mut deadline)
    }

    /// Like [`PublishedBlock::run_with_helpers`], with the cycle deadline that `Op::Deadline`
    /// reads. Deadline requests from the memory lower `deadline`.
    pub fn run_with_deadline(
        &self,
        thread: &mut GuestThread,
        memory: &mut dyn GuestMemory,
        helpers: &dyn StateHelpers,
        deadline: &mut u64,
    ) -> Result<BlockExit, ExecutionError> {
        if thread.cpu.isa() != self.guest_isa {
            return Err(ExecutionError::WrongGuestIsa);
        }
        if let Some(fault) = thread.pending_fault {
            return Ok(BlockExit::Fault(fault));
        }
        let pc = thread.cpu.pc();
        if pc != self.guest.start {
            return Err(ExecutionError::WrongGuestPc {
                expected: self.guest.start,
                actual: pc,
            });
        }
        let thread_id = thread.id;
        let mut frame = Frame::new(pc);
        frame.deadline = *deadline;
        // Custom registers occupy the general slots by index, the cycle counter included.
        let cycle_slot = match &thread.cpu {
            CpuState::Custom(state) => state
                .layout()
                .cycle_counter()
                .map(usize::from)
                .filter(|&slot| slot < frame.general.len()),
            _ => None,
        };
        // Generated code and state helpers reach the CPU state through this pointer while the
        // call runs. A state helper reloads the frame, including the vector pointer, after it
        // returns.
        let cpu: *mut CpuState = &mut thread.cpu;
        // SAFETY: `cpu` points to the uniquely borrowed thread state for this call.
        frame.load(unsafe { &mut *cpu })?;
        let mut context = MemoryContext {
            memory,
            isa: self.guest_isa,
            pc,
            thread: thread_id,
            cpu,
            helpers,
            failure: None,
            cycle_slot,
        };
        // SAFETY: Only this crate can construct MachineCode. The unsafe manager contract ensures
        // its executable entry is exactly the generated code and lives for the entire call.
        // Both ABI arguments and the optional AArch64 vector pointer refer to live,
        // uniquely borrowed storage for this call only.
        let status = unsafe {
            let entry: Entry = std::mem::transmute(self.image.entry().as_ptr());
            entry(
                &mut frame,
                (&mut context as *mut MemoryContext<'_>).cast(),
                run_helper,
            )
        };
        let failure = context.failure.take();
        frame.store(&mut thread.cpu);
        *deadline = frame.deadline;
        if i64::from(status) == lower::DISPATCH {
            let next = GuestAddress(frame.next_pc);
            thread.cpu.set_pc(next);
            return Ok(BlockExit::Dispatch(next));
        }
        let stopped = GuestAddress(frame.fault_pc);
        if !self.pcs.contains(&stopped) {
            return Err(ExecutionError::InvalidExit);
        }
        if i64::from(status) == lower::SIDE_EXIT {
            let next = GuestAddress(frame.next_pc);
            thread.cpu.set_pc(next);
            return Ok(BlockExit::SideExit { pc: stopped, next });
        }
        thread.cpu.set_pc(stopped);
        let (class, access) = match i64::from(status) {
            lower::SERVICE => {
                return Ok(BlockExit::Service {
                    pc: stopped,
                    code: frame.detail as u32,
                    data: frame.helper_value,
                });
            }
            lower::NONCANONICAL => (
                FaultClass::NonCanonicalAddress,
                Some((GuestAddress(frame.detail), AccessKind::Execute)),
            ),
            lower::ILLEGAL => (FaultClass::IllegalInstruction, None),
            lower::TRAP => (FaultClass::Trap(frame.detail as u32), None),
            lower::ALIGNMENT_READ => (
                FaultClass::Alignment,
                Some((GuestAddress(frame.detail), AccessKind::Read)),
            ),
            lower::ALIGNMENT_WRITE => (
                FaultClass::Alignment,
                Some((GuestAddress(frame.detail), AccessKind::Write)),
            ),
            lower::HELPER_FAILED => match failure {
                Some(HelperError::Guest(fault)) => (fault.class, fault.memory_access),
                Some(HelperError::Memory(error)) => return Err(ExecutionError::Memory(error)),
                Some(HelperError::State(failure)) => {
                    return Err(ExecutionError::Helper {
                        pc: stopped,
                        failure,
                    });
                }
                Some(HelperError::Panic(payload)) => resume_unwind(payload),
                None => return Err(ExecutionError::InvalidExit),
            },
            _ => return Err(ExecutionError::InvalidExit),
        };
        let fault = GuestFault {
            pc: stopped,
            thread: thread_id,
            class,
            memory_access: access,
        };
        thread.pending_fault = Some(fault);
        Ok(BlockExit::Fault(fault))
    }
}

struct MemoryContext<'a> {
    memory: &'a mut dyn GuestMemory,
    isa: GuestIsa,
    /// The block entry PC. The runner reports faults at the stopping instruction instead.
    pc: GuestAddress,
    thread: GuestThreadId,
    cpu: *mut CpuState,
    helpers: &'a dyn StateHelpers,
    failure: Option<HelperError>,
    /// The frame slot of a custom layout's cycle counter, passed to `GuestMemory::set_time`.
    cycle_slot: Option<usize>,
}

enum HelperError {
    Guest(GuestFault),
    Memory(MemoryError),
    State(HelperFailure),
    Panic(Box<dyn Any + Send>),
}

unsafe extern "C" fn run_helper(
    frame: *mut Frame,
    context: *mut c_void,
    address: u64,
    value: u64,
    options: u32,
) -> u32 {
    // SAFETY: This callback is private and is only passed to code generated by this crate.
    // That code forwards the live pointers without modification.
    let (frame, context) = unsafe { (&mut *frame, &mut *context.cast::<MemoryContext<'_>>()) };
    match options {
        lower::DIV_UNSIGNED => {
            frame.helper_value = address.checked_div(value).unwrap_or(0);
            return 0;
        }
        lower::DIV_SIGNED => {
            frame.helper_value = if value == 0 {
                0
            } else {
                (address as i64).wrapping_div(value as i64) as u64
            };
            return 0;
        }
        _ if options & lower::STATE_HELPER != 0 => {
            return context.state_helper(frame, HelperId(options as u16), address, value);
        }
        _ => {}
    }
    let call = catch_unwind(AssertUnwindSafe(|| {
        if let Some(slot) = context.cycle_slot {
            // Compiled code stores the cycle counter to the frame before each access.
            context.memory.set_time(frame.general[slot]);
        }
        let value = u128::from(value) | (u128::from(frame.helper_high) << 64);
        let result = context.access(
            GuestAddress(address),
            value,
            options,
            &mut frame.helper_vectors,
        );
        if let Some(request) = context.memory.take_deadline_request() {
            frame.deadline = frame.deadline.min(request);
        }
        result
    }));
    match call {
        Ok(Ok(value)) => {
            frame.helper_value = value as u64;
            frame.helper_high = (value >> 64) as u64;
            0
        }
        Ok(Err(error)) => {
            context.failure = Some(error);
            1
        }
        Err(payload) => {
            context.failure = Some(HelperError::Panic(payload));
            1
        }
    }
}

impl MemoryContext<'_> {
    /// Synchronizes the frame with the thread state around one state helper call.
    fn state_helper(&mut self, frame: &mut Frame, helper: HelperId, data: u64, pc: u64) -> u32 {
        let cpu = self.cpu;
        let helpers = self.helpers;
        let call = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: Generated code is suspended in this call, and the pointer refers to the
            // thread state that `run_with_helpers` borrows uniquely for its whole duration.
            let cpu = unsafe { &mut *cpu };
            frame.store(cpu);
            let result = helpers.call(helper, data, GuestAddress(pc), cpu);
            frame.load(cpu).expect("the block ISA was checked on entry");
            result
        }));
        match call {
            Ok(Ok(())) => 0,
            Ok(Err(failure)) => {
                self.failure = Some(HelperError::State(failure));
                1
            }
            Err(payload) => {
                self.failure = Some(HelperError::Panic(payload));
                1
            }
        }
    }

    fn access(
        &mut self,
        address: GuestAddress,
        value: u128,
        options: u32,
        vectors: &mut [u8; 32],
    ) -> Result<u128, HelperError> {
        let width = NonZeroU8::new(options as u8).expect("generated width is nonzero");
        let alignment =
            NonZeroU8::new((options >> 8) as u8).expect("generated alignment is nonzero");
        let big_endian = options & (1 << 16) != 0;
        let write = options & lower::MEMORY_WRITE != 0;
        let access = if write {
            AccessKind::Write
        } else {
            AccessKind::Read
        };
        bifrost_core::validate_guest_access(self.isa, address, width, alignment).map_err(
            |(address, class)| {
                HelperError::Guest(GuestFault {
                    pc: self.pc,
                    thread: self.thread,
                    class,
                    memory_access: Some((address, access)),
                })
            },
        )?;

        let width = usize::from(width.get());
        if options & lower::MEMORY_VECTOR != 0 {
            let data = &mut vectors[..width];
            if write && big_endian {
                data.reverse();
            }
            let result = if write {
                self.memory.write(address, data)
            } else {
                self.memory.read(address, data)
            };
            if !write && big_endian {
                data.reverse();
            }
            return result
                .map(|()| 0)
                .map_err(|error| self.access_error(access, error));
        }
        let start = if big_endian { 16 - width } else { 0 };
        let range = start..start + width;
        let result = if options & lower::MEMORY_COMPARE_EXCHANGE != 0 {
            self.memory
                .compare_exchange_le(address, width, value as u64, (value >> 64) as u64)
                .map(u128::from)
        } else if options & lower::MEMORY_ATOMIC_SWAP != 0 {
            self.memory
                .swap_le(address, width, value as u64)
                .map(u128::from)
        } else if options & lower::MEMORY_ATOMIC_ADD != 0 {
            self.memory
                .fetch_add_le(address, width, value as u64)
                .map(u128::from)
        } else if options & lower::MEMORY_ATOMIC_CLEAR != 0 {
            self.memory
                .fetch_clear_le(address, width, value as u64)
                .map(u128::from)
        } else if options & lower::MEMORY_ATOMIC_SET != 0 {
            self.memory
                .fetch_set_le(address, width, value as u64)
                .map(u128::from)
        } else if write {
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            self.memory.write(address, &bytes[range]).map(|()| 0)
        } else {
            let mut bytes = [0; 16];
            self.memory.read(address, &mut bytes[range]).map(|()| {
                if big_endian {
                    u128::from_be_bytes(bytes)
                } else {
                    u128::from_le_bytes(bytes)
                }
            })
        };
        result.map_err(|error| self.access_error(access, error))
    }

    fn access_error(&self, access: AccessKind, error: MemoryError) -> HelperError {
        match error.guest_fault(self.pc, self.thread, access) {
            Some(fault) => HelperError::Guest(fault),
            None => HelperError::Memory(error),
        }
    }
}
