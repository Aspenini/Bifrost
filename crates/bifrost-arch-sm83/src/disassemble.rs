//! Instruction lengths and mnemonics.

/// The length in bytes of the instruction that starts with `opcode`.
pub const fn instruction_length(opcode: u8) -> u8 {
    match opcode {
        0xcb | 0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 | 0xe0 | 0xf0 | 0xe8 | 0xf8 => 2,
        _ if opcode < 0x40 && opcode & 7 == 6 => 2,
        0xc6 | 0xce | 0xd6 | 0xde | 0xe6 | 0xee | 0xf6 | 0xfe => 2,
        0x01 | 0x11 | 0x21 | 0x31 | 0x08 | 0xea | 0xfa => 3,
        0xc2 | 0xc3 | 0xca | 0xd2 | 0xda | 0xc4 | 0xcc | 0xcd | 0xd4 | 0xdc => 3,
        _ => 1,
    }
}

const R8: [&str; 8] = ["B", "C", "D", "E", "H", "L", "(HL)", "A"];
const R16: [&str; 4] = ["BC", "DE", "HL", "SP"];
const STACK: [&str; 4] = ["BC", "DE", "HL", "AF"];
const CONDITION: [&str; 4] = ["NZ", "Z", "NC", "C"];
const ALU: [&str; 8] = [
    "ADD A,", "ADC A,", "SUB", "SBC A,", "AND", "XOR", "OR", "CP",
];
const SHIFT: [&str; 8] = ["RLC", "RRC", "RL", "RR", "SLA", "SRA", "SWAP", "SRL"];

/// The mnemonic of the instruction in `bytes`, which holds at least
/// [`instruction_length`] bytes. `pc` resolves relative jumps.
pub fn disassemble(pc: u16, bytes: &[u8]) -> String {
    let opcode = bytes[0];
    let n8 = bytes.get(1).copied().unwrap_or(0);
    let n16 = u16::from_le_bytes([n8, bytes.get(2).copied().unwrap_or(0)]);
    let (y, z) = (usize::from((opcode >> 3) & 7), usize::from(opcode & 7));
    let pair = usize::from((opcode >> 4) & 3);
    let relative = pc.wrapping_add(2).wrapping_add(n8 as i8 as u16);
    match opcode {
        0x00 => "NOP".into(),
        0x10 => "STOP".into(),
        0x76 => "HALT".into(),
        0xf3 => "DI".into(),
        0xfb => "EI".into(),
        0x07 => "RLCA".into(),
        0x0f => "RRCA".into(),
        0x17 => "RLA".into(),
        0x1f => "RRA".into(),
        0x27 => "DAA".into(),
        0x2f => "CPL".into(),
        0x37 => "SCF".into(),
        0x3f => "CCF".into(),
        0x08 => format!("LD (${n16:04X}), SP"),
        0x18 => format!("JR ${relative:04X}"),
        0x20 | 0x28 | 0x30 | 0x38 => format!("JR {}, ${relative:04X}", CONDITION[y - 4]),
        0x01 | 0x11 | 0x21 | 0x31 => format!("LD {}, ${n16:04X}", R16[pair]),
        0x09 | 0x19 | 0x29 | 0x39 => format!("ADD HL, {}", R16[pair]),
        0x02 => "LD (BC), A".into(),
        0x12 => "LD (DE), A".into(),
        0x22 => "LD (HL+), A".into(),
        0x32 => "LD (HL-), A".into(),
        0x0a => "LD A, (BC)".into(),
        0x1a => "LD A, (DE)".into(),
        0x2a => "LD A, (HL+)".into(),
        0x3a => "LD A, (HL-)".into(),
        0x03 | 0x13 | 0x23 | 0x33 => format!("INC {}", R16[pair]),
        0x0b | 0x1b | 0x2b | 0x3b => format!("DEC {}", R16[pair]),
        _ if opcode < 0x40 && z == 4 => format!("INC {}", R8[y]),
        _ if opcode < 0x40 && z == 5 => format!("DEC {}", R8[y]),
        _ if opcode < 0x40 && z == 6 => format!("LD {}, ${n8:02X}", R8[y]),
        0x40..=0x7f => format!("LD {}, {}", R8[y], R8[z]),
        0x80..=0xbf => format!("{} {}", ALU[y], R8[z]),
        0xc6 | 0xce | 0xd6 | 0xde | 0xe6 | 0xee | 0xf6 | 0xfe => {
            format!("{} ${n8:02X}", ALU[y])
        }
        0xc0 | 0xc8 | 0xd0 | 0xd8 => format!("RET {}", CONDITION[y]),
        0xc9 => "RET".into(),
        0xd9 => "RETI".into(),
        0xc1 | 0xd1 | 0xe1 | 0xf1 => format!("POP {}", STACK[pair]),
        0xc5 | 0xd5 | 0xe5 | 0xf5 => format!("PUSH {}", STACK[pair]),
        0xc2 | 0xca | 0xd2 | 0xda => format!("JP {}, ${n16:04X}", CONDITION[y]),
        0xc3 => format!("JP ${n16:04X}"),
        0xe9 => "JP HL".into(),
        0xc4 | 0xcc | 0xd4 | 0xdc => format!("CALL {}, ${n16:04X}", CONDITION[y]),
        0xcd => format!("CALL ${n16:04X}"),
        0xc7 | 0xcf | 0xd7 | 0xdf | 0xe7 | 0xef | 0xf7 | 0xff => {
            format!("RST ${:02X}", y * 8)
        }
        0xe0 => format!("LDH ($FF{n8:02X}), A"),
        0xf0 => format!("LDH A, ($FF{n8:02X})"),
        0xe2 => "LD ($FF00+C), A".into(),
        0xf2 => "LD A, ($FF00+C)".into(),
        0xea => format!("LD (${n16:04X}), A"),
        0xfa => format!("LD A, (${n16:04X})"),
        0xe8 => format!("ADD SP, {}", n8 as i8),
        0xf8 => format!("LD HL, SP{:+}", n8 as i8),
        0xf9 => "LD SP, HL".into(),
        0xcb => {
            let (y, z) = (usize::from((n8 >> 3) & 7), usize::from(n8 & 7));
            match n8 >> 6 {
                0 => format!("{} {}", SHIFT[y], R8[z]),
                1 => format!("BIT {y}, {}", R8[z]),
                2 => format!("RES {y}, {}", R8[z]),
                _ => format!("SET {y}, {}", R8[z]),
            }
        }
        _ => format!("DB ${opcode:02X}"),
    }
}
