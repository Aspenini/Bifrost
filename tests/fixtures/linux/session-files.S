/* Self-authored Linux x86-64 fixture for application-provided files. */
.global _start
.text
_start:
    /* Water's ELF64 fixtures use 32-bit register writes in long mode. */
    movq $-1, %r12
    movl $0xffffffff, %r12d
    movabsq $0xffffffff, %r11
    cmpq %r11, %r12
    jne fail
    movabsq $0x1122334455667788, %r13
    movq %r13, buffer
    movl %r12d, buffer
    movq buffer, %r13
    movabsq $0x11223344ffffffff, %r14
    cmpq %r14, %r13
    jne fail
    movq $-1, %r15
    movl buffer, %r15d
    cmpq %r11, %r15
    jne fail
    xorl %r12d, %r12d
    jne fail
    cmpq $0, %r12
    jne fail

    movl $257, %eax
    movq $-100, %rdi
    movq $input_path, %rsi
    movq $0x80000, %rdx
    syscall
    cmpq $3, %rax
    jne fail

    movq $0, %rax
    movq $3, %rdi
    movq $0, %rsi
    movq $8, %rdx
    syscall
    cmpq $-14, %rax
    jne fail

    movq $0, %rax
    movq $3, %rdi
    movq $buffer, %rsi
    movq $8, %rdx
    syscall
    cmpq $4, %rax
    jne fail

    movq $3, %rax
    movq $3, %rdi
    syscall
    cmpq $0, %rax
    jne fail

    movq $2, %rax
    movq $save_path, %rdi
    movq $0x241, %rsi
    movq $0600, %rdx
    syscall
    cmpq $3, %rax
    jne fail

    movq $1, %rax
    movq $3, %rdi
    movq $buffer, %rsi
    movq $4, %rdx
    syscall
    cmpq $4, %rax
    jne fail

    movq $8, %rax
    movq $3, %rdi
    movq $0, %rsi
    movq $1, %rdx
    syscall
    cmpq $4, %rax
    jne fail

    movq $3, %rax
    movq $3, %rdi
    syscall
    cmpq $0, %rax
    jne fail

    movq $2, %rax
    movq $save_path, %rdi
    movq $0x8401, %rsi
    movq $0, %rdx
    syscall
    cmpq $3, %rax
    jne fail

    movq $1, %rax
    movq $3, %rdi
    movq $buffer, %rsi
    movq $4, %rdx
    syscall
    cmpq $4, %rax
    jne fail

    movq $8, %rax
    movq $3, %rdi
    movq $0, %rsi
    movq $1, %rdx
    syscall
    cmpq $8, %rax
    jne fail

    movq $60, %rax
    movq $77, %rdi
    syscall
fail:
    movq $60, %rax
    movq $100, %rdi
    syscall

.section .rodata
input_path: .asciz "/game/input.bin"
save_path: .asciz "save.dat"
.bss
.p2align 3
buffer: .space 8
.section .note.GNU-stack,"",@progbits
