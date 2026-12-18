# swl's version: what `swl --version` prints and `swl status` compares.
# packages.swl (modules/swl.nix) sets it at runtime as SWL_CHANGE_NUMBER and
# SWL_CHANGE_TIMESTAMP, so that the commit of common is in no swl store path
# and a bump of common that does not touch swl does not change it.
#
# Bump it by hand in every change that alters swl's user-visible behaviour:
# changeNumber one higher, changeTimestamp the current time in UTC
# (`date -u +%Y-%m-%dT%H:%M:%SZ`). A merge or rebase that meets a bump on
# both sides needs no hand: swl's merge driver (`.gitattributes`, `swl
# merge-driver version`; interim until SL-493) takes the larger
# changeNumber plus one and the later changeTimestamp. `swl views` sets it
# in the repos' git config; swl's own merges and rebases pass it. Without
# it, resolve it by hand the same way. Keep the two settings one per line,
# as the driver parses them.
{
  changeNumber = 27;
  changeTimestamp = "2026-12-18T21:12:00Z";
}
