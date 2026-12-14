/* Link with -shared -soname libplugin.so -z separate-loadable-segments against libfixture.so. */
.global plugin_value
.type plugin_value, @function
.text
plugin_value:
    pushl %ebx
    call .Lpc_bx
    addl $_GLOBAL_OFFSET_TABLE_, %ebx
    call fixture_value@PLT
    addl .Lstate@GOTOFF(%ebx), %eax
    popl %ebx
    ret

.Linitialize:
    pushl %ebx
    call .Lpc_bx
    addl $_GLOBAL_OFFSET_TABLE_, %ebx
    movl .Lstate@GOTOFF(%ebx), %eax
    addl $35, %eax
    movl %eax, .Lstate@GOTOFF(%ebx)
    popl %ebx
    ret

.Lpc_bx:
    movl (%esp), %ebx
    ret

.section .init_array,"aw",@init_array
.long .Linitialize
.bss
.p2align 2
.Lstate: .space 4
.section .note.GNU-stack,"",@progbits
