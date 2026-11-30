//! Mnemonics for debuggers and traces.

/// The mnemonic of one opcode in the common Cowgod notation, including SUPER-CHIP
/// instructions. Opcodes that decode to nothing print as `DW 0xNNNN`.
pub fn disassemble(opcode: u16) -> String {
    let x = (opcode >> 8) & 0xf;
    let y = (opcode >> 4) & 0xf;
    let n = opcode & 0xf;
    let nn = opcode & 0xff;
    let nnn = opcode & 0xfff;
    match (opcode >> 12, nn, n) {
        (0x0, _, _) => match opcode {
            0x00e0 => "CLS".into(),
            0x00ee => "RET".into(),
            0x00c0..=0x00cf => format!("SCD {n}"),
            0x00fb => "SCR".into(),
            0x00fc => "SCL".into(),
            0x00fd => "EXIT".into(),
            0x00fe => "LOW".into(),
            0x00ff => "HIGH".into(),
            _ => format!("SYS 0x{nnn:03X}"),
        },
        (0x1, _, _) => format!("JP 0x{nnn:03X}"),
        (0x2, _, _) => format!("CALL 0x{nnn:03X}"),
        (0x3, _, _) => format!("SE V{x:X}, 0x{nn:02X}"),
        (0x4, _, _) => format!("SNE V{x:X}, 0x{nn:02X}"),
        (0x5, _, 0) => format!("SE V{x:X}, V{y:X}"),
        (0x6, _, _) => format!("LD V{x:X}, 0x{nn:02X}"),
        (0x7, _, _) => format!("ADD V{x:X}, 0x{nn:02X}"),
        (0x8, _, 0x0) => format!("LD V{x:X}, V{y:X}"),
        (0x8, _, 0x1) => format!("OR V{x:X}, V{y:X}"),
        (0x8, _, 0x2) => format!("AND V{x:X}, V{y:X}"),
        (0x8, _, 0x3) => format!("XOR V{x:X}, V{y:X}"),
        (0x8, _, 0x4) => format!("ADD V{x:X}, V{y:X}"),
        (0x8, _, 0x5) => format!("SUB V{x:X}, V{y:X}"),
        (0x8, _, 0x6) => format!("SHR V{x:X}, V{y:X}"),
        (0x8, _, 0x7) => format!("SUBN V{x:X}, V{y:X}"),
        (0x8, _, 0xe) => format!("SHL V{x:X}, V{y:X}"),
        (0x9, _, 0) => format!("SNE V{x:X}, V{y:X}"),
        (0xa, _, _) => format!("LD I, 0x{nnn:03X}"),
        (0xb, _, _) => format!("JP V0, 0x{nnn:03X}"),
        (0xc, _, _) => format!("RND V{x:X}, 0x{nn:02X}"),
        (0xd, _, _) => format!("DRW V{x:X}, V{y:X}, {n}"),
        (0xe, 0x9e, _) => format!("SKP V{x:X}"),
        (0xe, 0xa1, _) => format!("SKNP V{x:X}"),
        (0xf, 0x07, _) => format!("LD V{x:X}, DT"),
        (0xf, 0x0a, _) => format!("LD V{x:X}, K"),
        (0xf, 0x15, _) => format!("LD DT, V{x:X}"),
        (0xf, 0x18, _) => format!("LD ST, V{x:X}"),
        (0xf, 0x1e, _) => format!("ADD I, V{x:X}"),
        (0xf, 0x29, _) => format!("LD F, V{x:X}"),
        (0xf, 0x30, _) => format!("LD HF, V{x:X}"),
        (0xf, 0x33, _) => format!("LD B, V{x:X}"),
        (0xf, 0x55, _) => format!("LD [I], V{x:X}"),
        (0xf, 0x65, _) => format!("LD V{x:X}, [I]"),
        (0xf, 0x75, _) => format!("LD R, V{x:X}"),
        (0xf, 0x85, _) => format!("LD V{x:X}, R"),
        _ => format!("DW 0x{opcode:04X}"),
    }
}
