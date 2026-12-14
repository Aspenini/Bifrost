use bifrost_core::GuestAddress;
use bifrost_loader::LoadError;
use std::ops::Range;

const AT_NULL: u64 = 0;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;

/// Auxiliary values supplied by the process launcher.
#[derive(Default)]
pub struct StackAuxv<'a> {
    /// The launcher supplies scalar values and addresses that already refer to guest memory.
    /// The builder manages `AT_NULL`, `AT_RANDOM`, and `AT_EXECFN`.
    pub entries: &'a [(u64, u64)],
    /// The launcher supplies the 16 bytes referenced by `AT_RANDOM`, when needed.
    pub random: Option<[u8; 16]>,
    /// The executable path referenced by `AT_EXECFN`, when needed.
    pub executable: Option<&'a [u8]>,
}

/// A Linux ELF startup stack that can be copied into a guest address space.
#[derive(Debug)]
pub struct InitialStack {
    pub address: GuestAddress,
    pub bytes: Vec<u8>,
}

impl InitialStack {
    /// Builds the little-endian `argc`, `argv`, `envp`, and auxiliary vectors. Embedded
    /// pointers to stack data are guest addresses inside `range`. Copy the result to `address`
    /// and use that same 16-byte-aligned address as the initial stack pointer.
    ///
    /// The range excludes guard pages. The caller owns mapping the stack and sourcing any
    /// auxiliary data. Argument, environment, and executable-path bytes must be NUL-free.
    pub fn elf64(
        range: Range<u64>,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
    ) -> Result<Self, LoadError> {
        Self::build(range, args, environment, auxv, size_of::<u64>())
    }

    /// Builds the i386 startup stack with four-byte words and 16-byte alignment.
    pub fn elf32(
        range: Range<u64>,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
    ) -> Result<Self, LoadError> {
        if range.end > u64::from(u32::MAX) + 1
            || auxv
                .entries
                .iter()
                .any(|&(key, value)| (key | value) > u64::from(u32::MAX))
        {
            return Err(LoadError::Invalid(
                "ELF32 startup address or auxiliary value",
            ));
        }
        Self::build(range, args, environment, auxv, size_of::<u32>())
    }

    fn build(
        range: Range<u64>,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
        word: usize,
    ) -> Result<Self, LoadError> {
        const SIZE: LoadError = LoadError::Unsupported("initial stack size");
        if auxv
            .entries
            .iter()
            .any(|&(key, _)| matches!(key, AT_NULL | AT_RANDOM | AT_EXECFN))
        {
            return Err(LoadError::Invalid("reserved initial stack auxiliary entry"));
        }
        let aux_count = auxv
            .entries
            .len()
            .checked_add(
                1 + usize::from(auxv.random.is_some()) + usize::from(auxv.executable.is_some()),
            )
            .ok_or(SIZE)?;
        let vector_size = args
            .len()
            .checked_add(environment.len())
            .and_then(|count| count.checked_add(3))
            .and_then(|count| count.checked_add(aux_count.checked_mul(2)?))
            .and_then(|count| count.checked_mul(word))
            .ok_or(SIZE)?;
        let mut size = vector_size
            .checked_add(if auxv.random.is_some() { 16 } else { 0 })
            .ok_or(SIZE)?;
        for value in args
            .iter()
            .chain(environment)
            .copied()
            .chain(auxv.executable)
        {
            if value.contains(&0) {
                return Err(LoadError::Invalid("NUL in process argument"));
            }
            size = size
                .checked_add(value.len())
                .and_then(|size| size.checked_add(1))
                .ok_or(SIZE)?;
        }
        let address = range
            .end
            .checked_sub(size as u64)
            .map(|address| address & !15)
            .filter(|&address| address >= range.start)
            .ok_or(SIZE)?;

        let mut bytes = vec![0; size];
        let (vector, strings) = bytes.split_at_mut(vector_size);
        let mut words = vector.chunks_exact_mut(word);
        let mut write_word = |value: u64| {
            words
                .next()
                .unwrap()
                .copy_from_slice(&value.to_le_bytes()[..word])
        };
        let strings_base = address + vector_size as u64;
        let mut offset = 0;
        let mut copy_data = |value: &[u8], trailing_zeros: usize| {
            let pointer = strings_base + offset as u64;
            let end = offset + value.len();
            strings[offset..end].copy_from_slice(value);
            offset = end + trailing_zeros;
            pointer
        };

        write_word(args.len() as u64);
        for group in [args, environment] {
            for value in group {
                write_word(copy_data(value, 1));
            }
            write_word(0);
        }
        for &(key, value) in auxv.entries {
            write_word(key);
            write_word(value);
        }
        if let Some(random) = auxv.random {
            write_word(AT_RANDOM);
            write_word(copy_data(&random, 0));
        }
        if let Some(executable) = auxv.executable {
            write_word(AT_EXECFN);
            write_word(copy_data(executable, 1));
        }
        write_word(AT_NULL);
        write_word(0);
        Ok(Self {
            address: GuestAddress(address),
            bytes,
        })
    }
}
