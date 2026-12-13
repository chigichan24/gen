_start:
    mov x19, x0
    mov x20, x1
    mov x21, x2
    mov x22, x3
    mov x27, #0
    adr x0, k_total
    mov x1, #7
    bl find_int
    cbz x1, bad
    mov x23, x0
    adr x0, k_people
    mov x1, #8
    bl find_int
    cbz x1, bad
    cbz x0, bad
    mov x24, x0
    udiv x25, x23, x24
    msub x26, x25, x24, x23
    adr x0, s_each
    mov x1, #8
    bl put_str
    mov x0, x25
    bl put_int
    adr x0, s_rem
    mov x1, #13
    bl put_str
    mov x0, x26
    bl put_int
    adr x0, s_end
    mov x1, #1
    bl put_str
    mov x0, x27
    mov x8, #0
    svc #0
bad:
    adr x0, s_bad
    mov x1, #55
    bl put_str
    mov x0, x27
    mov x8, #0
    svc #0

put_str:
    cbz x1, 2f
1:  ldrb w12, [x0], #1
    cmp x27, x22
    b.hs 3f
    strb w12, [x21, x27]
    add x27, x27, #1
3:  subs x1, x1, #1
    b.ne 1b
2:  ret

put_int:
    sub sp, sp, #32
    mov x9, #0
    mov x10, #10
1:  udiv x11, x0, x10
    msub x12, x11, x10, x0
    add x12, x12, #48
    strb w12, [sp, x9]
    add x9, x9, #1
    mov x0, x11
    cbnz x0, 1b
2:  sub x9, x9, #1
    ldrb w12, [sp, x9]
    cmp x27, x22
    b.hs 3f
    strb w12, [x21, x27]
    add x27, x27, #1
3:  cbnz x9, 2b
    add sp, sp, #32
    ret

find_int:
    mov x9, #0
1:  add x10, x9, x1
    cmp x10, x20
    b.hi not_found
    mov x11, #0
2:  cmp x11, x1
    b.eq matched
    add x12, x9, x11
    ldrb w13, [x19, x12]
    ldrb w14, [x0, x11]
    cmp w13, w14
    b.ne 3f
    add x11, x11, #1
    b 2b
3:  add x9, x9, #1
    b 1b
matched:
    add x9, x9, x1
4:  cmp x9, x20
    b.hs not_found
    ldrb w13, [x19, x9]
    cmp w13, #32
    b.eq 5f
    cmp w13, #58
    b.eq 5f
    b digits
5:  add x9, x9, #1
    b 4b
digits:
    mov x0, #0
    mov x15, #0
    mov x10, #10
6:  cmp x9, x20
    b.hs 7f
    ldrb w13, [x19, x9]
    sub w13, w13, #48
    cmp w13, #9
    b.hi 7f
    mul x0, x0, x10
    add x0, x0, x13
    add x9, x9, #1
    add x15, x15, #1
    b 6b
7:  cmp x15, #0
    cset x1, ne
    ret
not_found:
    mov x1, #0
    ret

k_total:  .ascii "\"total\""
k_people: .ascii "\"people\""
s_each:   .ascii "{\"each\":"
s_rem:    .ascii ",\"remainder\":"
s_end:    .ascii "}"
s_bad:    .ascii "{\"error\":\"need integers total and people (people > 0)\"}"
