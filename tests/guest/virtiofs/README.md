# Shared folder

`check.py`, run on the host against a running VM with a shared folder
(`lyon-ctl set VM --share PATH[:ro]`, a start, then `lyon-ctl guest-tools
VM`). It tests the share the VM runs with, read-write or read-only, in a
folder of its own (`PATH/lyon-share-test`, deleted when it passes), and
prints PASS or FAILED.

    tests/guest/virtiofs/check.py win11 [READS]

Read-write: names (case, non-ASCII), READS reads of 1 GiB against the host's
hash, copy speeds both ways, writes, renames, 500 small files, reads right
after a service restart, the service coming back after a too-long name, and
on the host what Windows wrote. Takes a few minutes; it needs 2 GiB free on
the shared folder's disk and 1 GiB on C:. Read-only: reads work, writes,
changes and renames are refused, the host's files are unchanged.
