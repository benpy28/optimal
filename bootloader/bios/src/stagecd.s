# Optimal Boot, BIOS stage 1 for CDs: the first 2048 bytes of the El Torito
# "no emulation" boot image.
#
# The BIOS loads this sector at 0x7C00 (as 07C0:0000) and jumps to it with
# the CD's drive number in DL; INT 13h AH=42h then reads the disc in its own
# 2048-byte sectors. Stage 2 follows from the image's second sector: this
# loads it to 0x8000, checks its magic, and jumps to its entry at 0x8040
# with the drive still in DL. That overwrites this sector's second half, so
# this is only its first 1024 bytes; optimal-boot-install pads it.
#
# The image finds itself on the disc through the standard boot information
# table, which the ISO tool writes at offset 8 (`-boot-info-table`).
# The AH=41h extension check is left out: El Torito requires AH=42h of a
# BIOS that boots CDs, but not every one answers AH=41h for them.

.section .stagecd, "awx"
.code16
.global stagecd_start
stagecd_start:
    cli
    ljmp    $0, $cd_norm
    .org    8
cd_info:                            # the boot information table (56 bytes)
    .long   0                       # 0x08 primary volume descriptor's LBA
cd_info_lba:
    .long   0                       # 0x0C this image's LBA
    .long   0, 0                    # 0x10 image length, checksum
    .org    0x40
cd_sectors:
    .word   0                       # 0x40 stage 2's length in 2048-byte
                                    #      sectors (optimal-boot-install)
    .org    0x48
    .ascii  "OBCDBOOT"              # 0x48 what optimal-boot-install checks
cd_norm:
    xor     %ax, %ax
    mov     %ax, %ds
    mov     %ax, %es
    mov     %ax, %ss
    mov     $0x7c00, %sp
    sti
    cld
    mov     %dl, cd_drive

    mov     cd_sectors, %cx
    test    %cx, %cx
    jz      cd_no_table
    mov     cd_info_lba, %eax
    test    %eax, %eax
    jz      cd_no_table
    inc     %eax                    # stage 2 starts one sector in
    mov     %eax, cd_dap_lba
cd_loop:
    mov     %cx, %ax
    cmp     $16, %ax                # 32 KiB per request
    jbe     1f
    mov     $16, %ax
1:  mov     %ax, cd_dap_count
    push    %cx
    push    %ax
    mov     $6, %di                 # tries: a disc may still be spinning up
2:  mov     $0x42, %ah
    mov     cd_drive, %dl
    mov     $cd_dap, %si
    int     $0x13
    jnc     3f
    xor     %ah, %ah                # reset the drive, then retry
    mov     cd_drive, %dl
    int     $0x13
    dec     %di
    jnz     2b
    mov     $cd_msg_disk, %si
    jmp     cd_fail
3:  pop     %ax
    pop     %cx
    sub     %ax, %cx
    movzwl  %ax, %eax
    add     %eax, cd_dap_lba
    shl     $7, %ax                 # sectors * 2048 / 16 = paragraphs
    add     %ax, cd_dap_seg
    test    %cx, %cx
    jnz     cd_loop

    mov     $0x8000, %si
    mov     $cd_magic, %di
    mov     $8, %cx
    repe cmpsb
    jne     cd_bad_stage2
    mov     cd_drive, %dl
    ljmp    $0, $0x8040

cd_no_table:
    mov     $cd_msg_table, %si
    jmp     cd_fail
cd_bad_stage2:
    mov     $cd_msg_bad, %si
cd_fail:
    push    %si
    mov     $cd_msg_pre, %si
    call    cd_puts
    pop     %si
    call    cd_puts
    int     $0x18                   # next boot device
    cli
1:  hlt
    jmp     1b

cd_puts:
    lodsb
    test    %al, %al
    jz      2f
    push    %si
    mov     $0x0e, %ah              # teletype
    xor     %bx, %bx
    int     $0x10
    mov     $0x3f8, %dx             # and COM1
    out     %al, %dx
    pop     %si
    jmp     cd_puts
2:  ret

cd_msg_pre:   .asciz "OPTIMAL-BOOT: FATAL: CD stage 1: "
cd_msg_table: .asciz "no boot information table (make the ISO with -boot-info-table)\r\n"
cd_msg_disk:  .asciz "disc read failed\r\n"
cd_msg_bad:   .asciz "stage 2 missing\r\n"
cd_magic:     .ascii "OBSTAGE2"
cd_drive:     .byte 0
    .balign 4
cd_dap:
    .byte   16, 0
cd_dap_count:
    .word   0
    .word   0
cd_dap_seg:
    .word   0x0800
cd_dap_lba:
    .long   0, 0
    .org    0x400
