# 2026-12-14 Real-Hardware Validation - 5069-L310ER firmware 36: batch BOOL writes sharing a DWORD

## Target

| Field | Value |
|---|---|
| Processor | CompactLogix 5380, 5069-L310ER/A |
| Firmware | 36 |
| Topology | Direct Ethernet to the controller's embedded port, route `[1,0]` (CPU slot 0) |
| Binding | Rust, scratch programs against the library |
| Test tag | A dedicated controller-scope `BOOL[64]` created for this test, not used by the program |

## Safety and Restore Plan

Writes were authorized by the maintainer for the dedicated test tag only. The
starting value was captured as the raw two packed DWORDs with a plain Read
Tag, and checked unchanged two seconds later to confirm the program does not
write the tag. Every run ended by writing each touched bit back to its
starting value and comparing the raw DWORDs with the captured ones.

## Before the Fix

Starting from all zeros, bits 0, 1, 5, 7 and 31 were written one call at a
time with `write_tag`, then bits 32, 33, 40, 62 and 63 in one `execute_batch`:

| DWORD | Expected | Read back |
|---|---|---|
| 0 (single writes) | `800000A3` | `800000A3` |
| 1 (one batch) | `C0000103` | `80000000` |

Only the last batch write to the second DWORD survived. The tag was restored
to `00000000 00000000` and confirmed.

## After the Fix

Starting from `800000A3 C0000103`, one `execute_batch` changed ten bits across
both DWORDs (bits 0, 1, 32, 33, 63 cleared; 2, 3, 4, 34, 35 set), and a second
batch restored them:

| Step | Expected | Read back |
|---|---|---|
| After the change batch | `800000BC 4000010C` | `800000BC 4000010C` |
| After the restore batch | `800000A3 C0000103` | `800000A3 C0000103` |

## Later Revision

This capture was taken on the first version of the fix, which sent all the
bit writes of one word in the same packet, each carrying the earlier bits.
Review showed that a bit the controller rejected was then written by the next
operation. The revised fix sends a dependent write in a later packet and
builds it from the value the controller accepted. That packet layout was not
rerun on the controller; it is covered by simulator regressions that reject
writes at chosen positions and compare every result with the readback.

## Restore Confirmation

Raw DWORDs equal to the captured starting value after every run. The tag was
left at a known pattern agreed with the maintainer.

## Verdict

PASS.
