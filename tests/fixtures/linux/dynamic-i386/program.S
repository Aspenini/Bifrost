/* Freestanding ET_EXEC. Link against libfixture.so and the fixture libdl.so.2
   with -z separate-loadable-segments -rpath '$ORIGIN/lib' --dynamic-linker=/lib/ld-linux.so.2.
   Use --init=program_init to exercise DT_INIT after the library's DT_INIT_ARRAY. */
.global _start, program_init
.text
program_init:
    movl fixture_ready, %eax
    movl %eax, startup_value
    ret

_start:
    movl startup_value, %eax
    cmpl $7, %eax
    jne fail
    movl fixture_copy, %eax     /* R_386_COPY transfers the initial data. */
    cmpl $0x12345678, %eax
    jne fail
    call fixture_value@PLT
    cmpl $7, %eax
    jne fail

    pushl $2                   /* RTLD_NOW | RTLD_LOCAL */
    pushl $plugin_name
    call dlopen@PLT
    addl $8, %esp
    cmpl $0, %eax
    je fail
    movl %eax, %esi
    pushl $entry_name
    pushl %esi
    call dlsym@PLT
    addl $8, %esp
    cmpl $0, %eax
    je fail
    movl %eax, %edi
    call *%edi
    cmpl $42, %eax              /* Plugin constructor plus a call into the startup library. */
    jne fail

    pushl $2
    pushl $plugin_name
    call dlopen@PLT
    addl $8, %esp
    cmpl %esi, %eax
    jne fail
    call *%edi
    cmpl $42, %eax              /* Reopening does not rerun the initializer. */
    jne fail

    pushl $entry_name
    pushl $0                    /* RTLD_DEFAULT does not see the local plugin. */
    call dlsym@PLT
    addl $8, %esp
    cmpl $0, %eax
    jne fail
    call dlerror@PLT
    cmpl $0, %eax
    je fail
    movl (%eax), %eax
    cmpl $0x65646e75, %eax      /* The error begins with "unde". */
    jne fail
    call dlerror@PLT
    cmpl $0, %eax
    jne fail

    movl $1, %eax
    movl $42, %ebx
    int $0x80
fail:
    movl $1, %eax
    movl $99, %ebx
    int $0x80

.section .rodata
plugin_name: .asciz "libplugin.so"
entry_name: .asciz "plugin_value"
.bss
.p2align 2
startup_value: .space 4
.section .note.GNU-stack,"",@progbits
