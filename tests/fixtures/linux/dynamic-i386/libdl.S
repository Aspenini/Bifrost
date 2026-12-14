/* Link-only stub. Bifröst provides the three functions in the guest at run time. */
.global dlopen, dlsym, dlerror
.type dlopen, @function
.type dlsym, @function
.type dlerror, @function
.text
dlopen: ud2
dlsym:  ud2
dlerror: ud2
.section .note.GNU-stack,"",@progbits
