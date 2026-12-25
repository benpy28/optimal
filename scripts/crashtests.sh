# Deliberate crash tests: name -> text the crash report must contain.
# Sourced by build-iso.sh (to make one ISO each) and kernel-tests.sh (to check them).
# The kernel side lives in kernel/src/crashtest.rs.
declare -A CRASHTESTS=(
    [divide]="EXCEPTION #DE divide error"
    [invalid_opcode]="EXCEPTION #UD invalid opcode"
    [breakpoint_then_halt]="breakpoint returned, count 1"
    [general_protection]="EXCEPTION #GP general protection fault"
    [page_fault_read]="page not present on read in kernel mode"
    [page_fault_write]="page not present on write in kernel mode"
    [null_deref]="page fault at 0x0000000000000000"
    [write_rodata]="protection violation on write in kernel mode"
    [execute_data]="protection violation on instruction fetch in kernel mode"
    [double_fault]="EXCEPTION #DF double fault"
    [panic]="KERNEL PANIC: panicked at"
    [early_panic]="deliberate early panic from crashtest"
    [long_report]="deliberate panic at the end of a long report"
    [stack_overflow]="kernel stack overflow: the fault is in the boot stack's guard page"
    [write_relro]="protection violation on write in kernel mode"
    [write_text]="protection violation on write in kernel mode"
    [heap_double_free]="(size 64, align 8): double free"
    [heap_bad_pointer]="not the start of an object"
    [heap_wild_pointer]="not heap memory"
    [execute_heap]="protection violation on instruction fetch in kernel mode"
    [execute_direct_map]="protection violation on instruction fetch in kernel mode"
    # On another CPU, if there is one.
    [other_cpu_panic]="deliberate panic on another CPU"
    [other_cpu_page_fault]="page not present on read in kernel mode"
    [other_cpu_double_fault]="EXCEPTION #DF double fault"
    [other_cpu_stack_overflow]="kernel stack overflow: the fault is in the"
    [every_cpu_panic]="deliberate panic on every CPU"
)

# crash_ok <test> <log> <CPUs>: does the log hold the one right report?
crash_ok() {
    local test="$1" log="$2" smp="$3" reports=1
    if [ "$test" = breakpoint_then_halt ]; then reports=0; fi
    grep -qF "${CRASHTESTS[$test]}" "$log" 2>/dev/null || return 1
    if grep -q "did NOT fault" "$log"; then return 1; fi
    # One report, from the CPU that crashed first, whole.
    [ "$(grep -cE "OPTIMAL: (KERNEL PANIC|EXCEPTION)" "$log")" -eq "$reports" ] || return 1
    # Before the other CPUs are started there is only one.
    if [ "$smp" -gt 1 ] && [ "$reports" = 1 ] && [ "$test" != early_panic ]; then
        case "$test" in
            other_cpu_*) grep -qE "^on CPU 1 \(APIC ID 1\)$" "$log" || return 1 ;;
            every_cpu_*) grep -qE "^on CPU [0-9]+ \(APIC ID [0-9]+\)$" "$log" || return 1 ;;
            *) grep -qE "^on CPU 0 \(APIC ID 0\)$" "$log" || return 1 ;;
        esac
    fi
    # A report traces the calls back to where boot began: the test, run(),
    # and the boot code that called it.
    if [ "$test" = divide ]; then
        grep -qE "^  #2 +0x[0-9a-f]{16}  image \+ 0x[0-9a-f]+$" "$log" || return 1
    fi
}
