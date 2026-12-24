- Optimal Boot: anti-rollback part 3. On machines without a TPM the loader
  reads the floor from the `OptimalBootFloor` UEFI variable (non-volatile,
  boot-services-only, 20 bytes with a CRC-32C). A damaged variable or one
  with other attributes, such as one the OS created, is ignored with a
  warning and the newest-config rule applies. Six new boot cases and four
  mutants in `scripts/svn-case.sh`.
