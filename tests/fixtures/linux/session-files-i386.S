/* Static ELF32 fixture. Assemble with clang --target=i386-linux-gnu -c and link
   with ld.lld -m elf_i386 -static -z separate-loadable-segments. */
.global _start
.text
_start:
    movl 0(%esp), %eax
    cmpl $1, %eax
    jne fail
    movl 4(%esp), %eax
    movl 0(%eax), %eax
    cmpl $0x36383369, %eax    /* argv[0] starts with "i386". */
    jne fail
    movl %esp, %edi
    call check_arithmetic
    cmpl %edi, %esp
    jne fail

    movl $5, %eax              /* open("/game/input.bin", O_RDONLY) */
    movl $input_path, %ebx
    xorl %ecx, %ecx
    int $0x80
    cmpl $3, %eax
    jne fail
    movl %eax, %ebx

    movl $3, %eax              /* Invalid output buffer must leave the file offset intact. */
    movl $-2, %ecx
    movl $4, %edx
    int $0x80
    cmpl $-14, %eax
    jne fail

    movl $3, %eax              /* read(fd, buffer, 4) */
    movl $buffer, %ecx
    int $0x80
    cmpl $4, %eax
    jne fail
    movl $-1, %ebp
    movl buffer+1(%ebp), %eax  /* The effective address wraps at 32 bits. */
    cmpl $0x65766173, %eax     /* The file contains "save". */
    jne fail

    movl $6, %eax
    int $0x80
    cmpl $0, %eax
    jne fail

    movl $5, %eax              /* open("save.dat", O_WRONLY|O_CREAT|O_TRUNC, 0600) */
    movl $save_path, %ebx
    movl $0x241, %ecx
    movl $0600, %edx
    int $0x80
    cmpl $3, %eax
    jne fail
    movl %eax, %ebx
    movl $4, %eax
    movl $buffer, %ecx
    movl $4, %edx
    int $0x80
    cmpl $4, %eax
    jne fail
    movl $6, %eax
    int $0x80
    cmpl $0, %eax
    jne fail

    movl $1, %eax
    movl $77, %ebx
    int $0x80
fail:
    movl $1, %eax
    movl $100, %ebx
    int $0x80

check_arithmetic:
    leal -4(%edi), %eax
    cmpl %eax, %esp
    jne fail
    movl $-1, %eax
    addl $1, %eax
    jae fail                  /* 0xffffffff + 1 sets carry and zero. */
    jne fail
    subl $1, %eax
    cmpl $-1, %eax
    jne fail
    cmpl $0x7fffffff, %eax     /* -1 < INT_MAX even though their difference overflows. */
    jge fail
    ret

.section .rodata
input_path: .asciz "/game/input.bin"
save_path: .asciz "save.dat"
.bss
.p2align 2
buffer: .space 4
.section .note.GNU-stack,"",@progbits
