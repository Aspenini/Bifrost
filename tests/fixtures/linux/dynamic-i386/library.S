/* Link the PIC object with -shared -soname libfixture.so -z separate-loadable-segments. */
.global fixture_value, fixture_copy, fixture_ready
.type fixture_value, @function
.type fixture_copy, @object
.type fixture_ready, @object
.text
fixture_value:
    call .Lpc_dx
    addl $_GLOBAL_OFFSET_TABLE_, %edx
    movl fixture_ready@GOT(%edx), %eax
    movl (%eax), %eax
    ret

.Linitialize:
    call .Lpc_dx
    addl $_GLOBAL_OFFSET_TABLE_, %edx
    movl fixture_ready@GOT(%edx), %eax
    movl $7, (%eax)
    ret

.Lpc_dx:
    movl (%esp), %edx
    ret

.section .init_array,"aw",@init_array
.long .Linitialize
.data
.p2align 2
fixture_copy: .long 0x12345678
.size fixture_copy, .-fixture_copy
fixture_ready: .long 0
.size fixture_ready, .-fixture_ready
.section .note.GNU-stack,"",@progbits
