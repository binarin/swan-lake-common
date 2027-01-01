# copy-esp-to-boot1, which the two-disk templates run after every systemd-boot
# or lanzaboote install: the ESP on /boot copied to the one on /boot1, and
# with `canTouchEfiVariables` a UEFI boot entry for disk1's ESP (see
# disko-template-mdraid1-btrfs-luks's comment).
{
  pkgs,
  lib,
  canTouchEfiVariables,
}:
pkgs.writeShellApplication {
  name = "copy-esp-to-boot1";
  runtimeInputs = [
    pkgs.coreutils
    pkgs.util-linux
    pkgs.rsync
    pkgs.gnugrep
    pkgs.gnused
    pkgs.gawk
    pkgs.efibootmgr
  ];
  text = ''
    # Trouble with disk1 or the UEFI variables must not stop a deploy.
    give_up() {
      echo "warning: $1" >&2
      exit 0
    }
    if ! mountpoint -q /boot; then
      echo "error: /boot is not mounted" >&2
      exit 1
    fi
    mountpoint -q /boot1 || give_up "/boot1 is not mounted: the ESP on /boot is not copied to disk1"
    if [ "$(findmnt -n -o MAJ:MIN /boot)" = "$(findmnt -n -o MAJ:MIN /boot1)" ]; then
      echo "error: /boot and /boot1 are the same partition" >&2
      exit 1
    fi
    esp_partition=$(findmnt -n -o SOURCE /boot)
    copy_partition=$(findmnt -n -o SOURCE /boot1)
    rsync --recursive --times --modify-window=1 --checksum --delete /boot/ /boot1/ \
      || give_up "copying /boot to /boot1 failed: disk1 may not boot this generation"
    sync --file-system /boot1 || give_up "syncing /boot1 failed"
  ''
  + lib.optionalString canTouchEfiVariables ''

    if ! mountpoint -q /sys/firmware/efi/efivars; then
      echo "No EFI variables (not booted with EFI): no UEFI boot entry for /boot1." >&2
      exit 0
    fi
    # The number of the boot entry for systemd-boot on the partition with
    # this PARTUUID, if any.
    entry_for() {
      grep -i -F -e "$1" <<<"$entries" \
        | grep -i -F -e 'systemd-bootx64.efi' \
        | sed -n 's/^Boot\([0-9A-Fa-f]\{4\}\).*/\1/p' \
        | head -n 1 || true
    }
    # From the partition table itself: lsblk reads udev's database,
    # which a first install inside nixos-enter (a fresh /run) lacks.
    partuuid() {
      blkid -p -s PART_ENTRY_UUID -o value "$1" || true
    }
    entries=$(efibootmgr --verbose) || give_up "efibootmgr cannot read the UEFI boot entries"
    copy_partuuid=$(partuuid "$copy_partition")
    [ -n "$copy_partuuid" ] || give_up "no PARTUUID for $copy_partition: no UEFI boot entry for /boot1"
    copy_entry=$(entry_for "$copy_partuuid")
    if [ -z "$copy_entry" ]; then
      partition_name=$(basename "$(realpath "$copy_partition")")
      disk_name=$(basename "$(dirname "$(realpath "/sys/class/block/$partition_name")")")
      efibootmgr --create-only \
        --disk "/dev/$disk_name" \
        --part "$(cat "/sys/class/block/$partition_name/partition")" \
        --label 'Linux Boot Manager (disk1)' \
        --loader '\EFI\systemd\systemd-bootx64.efi' >/dev/null \
        || give_up "efibootmgr cannot add a UEFI boot entry for /boot1"
      entries=$(efibootmgr --verbose) || give_up "efibootmgr cannot read the UEFI boot entries"
      copy_entry=$(entry_for "$copy_partuuid")
      [ -n "$copy_entry" ] || give_up "efibootmgr made no UEFI boot entry for /boot1"
    fi
    boot_order=$(sed -n 's/^BootOrder: *//p' <<<"$entries" | tr '[:lower:]' '[:upper:]')
    copy_entry=''${copy_entry^^}
    if [[ ",$boot_order," != *",$copy_entry,"* ]]; then
      esp_partuuid=$(partuuid "$esp_partition")
      esp_entry=""
      if [ -n "$esp_partuuid" ]; then
        esp_entry=$(entry_for "$esp_partuuid")
      fi
      new_order=$(
        tr , '\n' <<<"$boot_order" \
          | awk -v after="''${esp_entry^^}" -v entry="$copy_entry" '
              $0 != "" { print }
              after != "" && $0 == after { print entry; added = 1 }
              END { if (!added) print entry }
            ' \
          | paste -s -d ,
      )
      efibootmgr --bootorder "$new_order" >/dev/null \
        || give_up "efibootmgr cannot put the UEFI boot entry for /boot1 in the boot order"
    fi
  '';
}
