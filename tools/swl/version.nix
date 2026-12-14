# swl's version: what `swl --version` prints and `swl status` compares.
# packages.swl (modules/swl.nix) sets it at runtime as SWL_CHANGE_NUMBER and
# SWL_CHANGE_TIMESTAMP, so that the commit of common is in no swl store path
# and a bump of common that does not touch swl does not change it.
#
# Bump it by hand in every change that alters swl's user-visible behaviour:
# changeNumber one higher, changeTimestamp the current time in UTC
# (`date -u +%Y-%m-%dT%H:%M:%SZ`). When a merge or rebase meets a bump on
# both sides, the bigger value wins: take the larger changeNumber (or that
# plus one) and the later changeTimestamp.
{
  changeNumber = 13;
  changeTimestamp = "2026-12-14T11:34:30Z";
}
