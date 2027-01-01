# Installs a system on disko-template-btrfs-raid1-luks with common's
# preservation and secure-boot modules onto two empty disks, as swan-lake's
# provision does (disko with the passphrase file, the Secure Boot keys and
# the initrd host key as extra files, nixos-install's bootloader step), and
# boots it under OVMF in setup mode. Every boot is unlocked by the passphrase
# typed over the initrd's SSH, which ssh trusts by its host certificate.
#   1. The first boot is signed already; it prepares the keys' enrolment.
#   2. The second boot enrolls them (systemd-boot, then a reboot) and runs
#      with Secure Boot on. `/` was rolled back, /persist and /local kept;
#      old roots are aged by the time they were rotated out.
#   3. Without disk1: the boot waits past the device timeouts without
#      emergency mode, the initrd's SSH answers, btrfs-boot-degraded
#      completes the boot, rollback included; a new disk then replaces the
#      missing one and a soft balance gives raid1 back.
#   4. Without disk0: the same from disk1's ESP, still signed.
# The degraded boots run on throwaway overlays of the disks and a copy of
# the firmware variables.
{
  pkgs,
  inputs,
  self,
}:
let
  inherit (pkgs) lib;
  sshKeys = import (pkgs.path + "/nixos/tests/ssh-keys.nix") pkgs;
  qemu-common = import (pkgs.path + "/nixos/lib/qemu-common.nix") {
    inherit lib;
    inherit (pkgs) stdenv;
  };
  passphrase = "correct horse battery staple";
  pkiBundle = "/persist/var/lib/sbctl";
  initrdHostKey = "/persist/etc/secrets/initrd/ssh_host_ed25519_key";
  disks = [
    "disk0"
    "disk1"
  ];

  installed =
    (inputs.nixpkgs.lib.nixosSystem {
      modules = [
        inputs.nixpkgs.nixosModules.readOnlyPkgs
        self.nixosModules.disko-template-btrfs-raid1-luks
        self.nixosModules.preservation
        (
          { modulesPath, ... }:
          {
            imports = [
              (modulesPath + "/testing/test-instrumentation.nix")
              (modulesPath + "/profiles/qemu-guest.nix")
            ];
            nixpkgs.pkgs = pkgs;
            system.stateVersion = "26.05";
            documentation.enable = false;
            networking.hostName = "raid1";

            disko.devices.disk = lib.listToAttrs (
              lib.imap0 (
                i: disk:
                lib.nameValuePair disk {
                  device = "/dev/vd${lib.elemAt [ "b" "c" ] i}";
                  # Quick key derivation, for the test only.
                  content.partitions.luks.content.extraFormatArgs = [ "--iter-time=1" ];
                }
              ) disks
            );
            swanLake.encryptedRoot.initrdSsh = {
              authorizedKeys = [ sshKeys.snakeOilPublicKey ];
              # Of the snake-oil Ed25519 host key, for 127.0.0.1, signed by
              # the snake-oil ECDSA key as host CA.
              hostCertificate = ../encrypted-root/_test-initrd-host-cert.pub;
              hostKeySource = initrdHostKey;
            };
            swanLake.btrfsRaid1.rootRollback.enable = true;
            swanLake.preservation.enable = true;
            swanLake.secureBoot = {
              enable = true;
              inherit pkiBundle;
            };
            boot.loader.efi.canTouchEfiVariables = true;
            # For replacing a disk.
            environment.systemPackages = [
              pkgs.gptfdisk
              pkgs.dosfstools
            ];

            fileSystems."/nix/store" = {
              device = "nix-store";
              fsType = "9p";
              neededForBoot = true;
              options = [
                "trans=virtio"
                "version=9p2000.L"
                "cache=loose"
              ];
            };
          }
        )
      ];
    }).config;
  inherit (installed.system.build) toplevel diskoScript;
  closure = pkgs.closureInfo { rootPaths = [ toplevel ]; };
  label = installed.swanLake.btrfsRaid1.label;
  qemu = qemu-common.qemuBinary pkgs.qemu_test;
in
pkgs.testers.runNixOSTest {
  name = "disko-template-btrfs-raid1-luks";

  nodes.installer = {
    virtualisation.emptyDiskImages = [
      4096
      4096
    ];
    virtualisation.memorySize = 2048;
    documentation.enable = false;
    nix.settings.substituters = lib.mkForce [ ];
    system.stateVersion = "26.05";
    environment.systemPackages = [
      pkgs.sbctl
      pkgs.btrfs-progs
    ];
  };

  testScript = ''
    import os
    import shlex
    import shutil
    import socket
    import subprocess
    import time

    tmp = os.environ.get("NIX_BUILD_TOP", "/tmp")
    passphrase = ${builtins.toJSON passphrase}
    label = ${builtins.toJSON label}

    installer.start()
    installer.wait_for_unit("multi-user.target")
    installer.succeed("udevadm settle")

    with subtest("format with the template"):
        installer.succeed(f"printf %s {shlex.quote(passphrase)} > ${installed.swanLake.encryptedRoot.installPassphraseFile}")
        installer.succeed("${diskoScript}")
        installer.succeed("findmnt /mnt/boot && findmnt /mnt/boot1 && findmnt /mnt/persist && findmnt /mnt/local")
        installer.succeed("btrfs filesystem show /mnt | grep -F 'Total devices 2'")

    with subtest("install with the Secure Boot keys and the initrd host key on /persist"):
        installer.succeed(
            "mkdir -p /mnt${pkiBundle}",
            "sbctl create-keys --disable-landlock --export /mnt${pkiBundle}/keys --database-path /mnt${pkiBundle}/GUID",
            "test -f /mnt${pkiBundle}/keys/db/db.key && test -f /mnt${pkiBundle}/GUID",
            "install -d -m 700 $(dirname /mnt${initrdHostKey})",
            "install -m 600 ${sshKeys.snakeOilEd25519PrivateKey} /mnt${initrdHostKey}",
            "mkdir -p /mnt/nix/store",
            "mount --bind /nix/store /mnt/nix/store",
            "nix-store --load-db < ${closure}/registration",
            "mkdir -p /mnt/etc && touch /mnt/etc/NIXOS",
            "mkdir -p /mnt/nix/var/nix/profiles",
            "nix-env -p /mnt/nix/var/nix/profiles/system --set ${toplevel}",
            "NIXOS_INSTALL_BOOTLOADER=1 nixos-enter --root /mnt -- ${toplevel}/bin/switch-to-configuration boot",
        )
        installer.succeed("ls /mnt/boot/EFI/Linux/*.efi && diff -r /mnt/boot /mnt/boot1")
        installer.succeed("sync")
        installer.shutdown()

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]

    vars_file = f"{tmp}/OVMF_VARS.fd"
    shutil.copy("${pkgs.OVMFFull.variables}", vars_file)
    os.chmod(vars_file, 0o644)

    def disk_image(i):
        return f"{installer.state_dir}/empty{i}.qcow2"

    # The installed system on the disks with these indices; `snapshot`
    # keeps its writes in throwaway overlays and adds a PCIe port for
    # plugging in a disk later.
    def make_machine(name, disk_indices, vars_file, snapshot=False):
        drive_args = []
        for i in disk_indices:
            drive_args += [
                f"-drive file={disk_image(i)},id=drive{i},if=none,werror=report"
                + (",snapshot=on" if snapshot else ""),
                f"-device virtio-blk-pci,drive=drive{i}",
            ]
        new_machine = create_machine(
            start_command=" ".join([
                "${qemu}",
                "-m 2048",
                "-virtfs local,path=/nix/store,security_model=none,mount_tag=nix-store",
                *drive_args,
                # Secure Boot in OVMF needs SMM, so q35.
                "-machine q35,smm=on",
                "-global driver=cfi.pflash01,property=secure,value=on",
                "-drive if=pflash,format=raw,unit=0,readonly=on,file=${pkgs.OVMFFull.firmware}",
                f"-drive if=pflash,format=raw,unit=1,file={vars_file}",
                f"-netdev user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:${toString installed.swanLake.encryptedRoot.initrdSsh.port}",
                "-device virtio-net-pci,netdev=net0",
                *(["-device pcie-root-port,id=hotplug-port,bus=pcie.0,chassis=1"] if snapshot else []),
            ]),
            name=name,
        )
        driver.machines_qemu.append(new_machine)
        return new_machine

    client_key = f"{tmp}/id_ecdsa"
    shutil.copy("${sshKeys.snakeOilPrivateKey}", client_key)
    os.chmod(client_key, 0o600)
    known_hosts = f"{tmp}/known_hosts"
    with open(known_hosts, "w") as f:
        f.write("@cert-authority [127.0.0.1]:* ${sshKeys.snakeOilPublicKey}\n")

    def initrd_ssh(command, stdin=None, tty=False):
        args = [
            "${pkgs.openssh}/bin/ssh", "-F", "/dev/null",
            "-i", client_key, "-o", "IdentitiesOnly=yes",
            "-o", f"UserKnownHostsFile={known_hosts}", "-o", "StrictHostKeyChecking=yes",
            "-o", "ConnectTimeout=5", "-p", str(port),
        ]
        if tty:
            args.append("-tt")
        try:
            return subprocess.run(
                args + ["root@127.0.0.1", command],
                input=stdin, capture_output=True, text=True, timeout=60,
            )
        except subprocess.TimeoutExpired:
            return subprocess.CompletedProcess(args, 255, "", "timeout")

    def initrd_succeed(command):
        result = initrd_ssh(command)
        print(result.stdout, result.stderr)
        assert result.returncode == 0, f"in the initrd: {command!r} failed"
        return result.stdout

    def pending_asks():
        result = initrd_ssh("for f in /run/systemd/ask-password/ask.*; do test -e \"$f\" && echo \"$f\"; done; true")
        return set(result.stdout.split()) if result.returncode == 0 else set()

    # Types the passphrase for the LUKS devices of the disks attached.
    def unlock(devices):
        retry(lambda _: initrd_ssh("test -e /etc/initrd-release").returncode == 0, timeout_seconds=300)
        retry(lambda _: len(pending_asks()) >= len(devices), timeout_seconds=120)
        lines = (passphrase + "\n") * (len(devices) + 1)
        result = initrd_ssh("systemd-tty-ask-password-agent --query", stdin=lines, tty=True)
        print(result.stdout, result.stderr)
        opened = " && ".join(f"test -b /dev/mapper/{d}" for d in devices)
        retry(lambda _: initrd_ssh(opened).returncode == 0, timeout_seconds=60)

    def secure_boot(m):
        # The SecureBoot variable: 4 bytes of attributes, then 1 when on.
        return m.succeed(
            "od -An -t u1 -j 4 -N 1 /sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
        ).strip() == "1"

    machine = make_machine("raid1", [0, 1], vars_file)

    with subtest("first boot, signed, in setup mode: unlock over SSH, the keys' enrolment prepared"):
        machine.start()
        unlock(["cryptroot0", "cryptroot1"])
        machine.wait_for_unit("multi-user.target")
        # nofail: the boot does not wait for the ESPs.
        machine.wait_until_succeeds("findmnt /boot && findmnt /boot1", timeout=120)
        machine.succeed(
            "findmnt -n -o FSTYPE / | grep -Fx btrfs",
            "btrfs filesystem show / | grep -F 'Total devices 2'",
            "btrfs filesystem df / | grep -F 'Data, RAID1'",
            "btrfs filesystem df / | grep -F 'Metadata, RAID1'",
            "findmnt /persist && findmnt /local && findmnt /var/lib/docker",
            "journalctl -b -u btrfs-root-rollback | grep -F 'Rotated the root out'",
            "findmnt /etc/machine-id || test -L /etc/machine-id",
        )
        assert not secure_boot(machine), "Secure Boot is on before the keys are enrolled"
        machine.wait_for_unit("prepare-sb-auto-enroll.service")
        machine.succeed(
            "test -f /boot/loader/keys/auto/PK.auth",
            "test -f /boot/loader/keys/auto/db.auth",
            "diff -r /boot /boot1",
        )
        machine_id = machine.succeed("cat /etc/machine-id").strip()
        machine.succeed(
            "touch /root-marker /persist/persist-marker /local/local-marker",
            # Old roots beside the one this boot's root becomes: one rotated
            # out long ago, with a nested subvolume, and one rotated out
            # recently whose own times are old.
            "mkdir -p /run/top && mount -o subvolid=5 /dev/disk/by-label/${label} /run/top",
            "btrfs subvolume create /run/top/old_roots/2000-01-01T00:00:00Z",
            "btrfs subvolume create /run/top/old_roots/2000-01-01T00:00:00Z/nested",
            "recent=$(date -u -d '-1 day' +%Y-%m-%dT%H:%M:%SZ); btrfs subvolume create /run/top/old_roots/$recent"
            " && touch -d 2000-01-01 /run/top/old_roots/$recent && echo $recent > /persist/recent-root",
            "umount /run/top",
            "sync",
        )
        machine.shutdown()

    with subtest("second boot: systemd-boot enrolls the keys, Secure Boot on; / rolled back, state kept"):
        # systemd-boot resets the machine after the enrolment.
        machine.start(allow_reboot=True)
        unlock(["cryptroot0", "cryptroot1"])
        machine.wait_for_unit("multi-user.target")
        assert secure_boot(machine), "Secure Boot is not on after the enrolment"
        machine.succeed(
            "bootctl status 2>/dev/null | grep -i 'secure boot: enabled'",
            "test ! -e /root-marker",
            "test -e /persist/persist-marker && test -e /local/local-marker",
            "mkdir -p /run/top && mount -o subvolid=5 /dev/disk/by-label/${label} /run/top",
            "ls /run/top/old_roots/*/root-marker",
            "test ! -e /run/top/old_roots/2000-01-01T00:00:00Z",
            "test -e /run/top/old_roots/$(cat /persist/recent-root)",
            "umount /run/top",
        )
        assert machine.succeed("cat /etc/machine-id").strip() == machine_id, "the machine ID changed"
        machine.succeed("touch /root-marker-2")
        machine.shutdown()

    def degraded_boot(missing, replace):
        present = 1 - missing
        present_device = f"cryptroot{present}"
        degraded_vars = f"{tmp}/OVMF_VARS-without-disk{missing}.fd"
        shutil.copy(vars_file, degraded_vars)
        degraded = make_machine(f"without-disk{missing}", [present], degraded_vars, snapshot=True)
        degraded.start()
        unlock([present_device])
        # Past systemd's default device timeout of 90 seconds: still waiting.
        time.sleep(120)
        initrd_succeed("test -e /etc/initrd-release")
        initrd_succeed("! systemctl is-active emergency.target && ! systemctl is-failed sysroot.mount btrfs-root-rollback.service")
        # The initrd has no grep.
        assert "sysroot.mount" in initrd_succeed("systemctl list-jobs --no-legend"), "sysroot.mount is not waiting"
        initrd_succeed("btrfs-boot-degraded")
        degraded.wait_for_unit("multi-user.target")
        assert secure_boot(degraded), "Secure Boot is off in a degraded boot"
        degraded.succeed(
            "findmnt -n -o OPTIONS / | grep -F degraded",
            "btrfs filesystem show / | grep -i missing",
            "journalctl -b -u btrfs-root-rollback | grep -F 'Rotated the root out'",
            "test ! -e /root-marker-2",
            "test -e /persist/persist-marker",
            "findmnt /var/lib/docker",
            # `degraded` too: the missing disk's ESP does not mount.
            "state=$(systemctl is-system-running --wait || true); echo \"$state\" | grep -Ex 'running|degraded'",
            "! systemctl is-active emergency.target",
        )
        # systemd-boot's LoaderDevicePartUUID: the ESP it was started from.
        loader = degraded.succeed(
            "tail -c +5 /sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
            " | tr -d '\\0' | tr '[:upper:]' '[:lower:]'"
        ).strip()
        esp = degraded.succeed(f"blkid -s PARTUUID -o value /dev/disk/by-partlabel/disk-disk{present}-ESP").strip()
        assert loader == esp, f"booted from {loader!r}, not from disk{present}'s ESP {esp!r}"

        if replace:
            new_disk = f"{tmp}/new-disk{missing}.qcow2"
            subprocess.run(["${pkgs.qemu_test}/bin/qemu-img", "create", "-f", "qcow2", new_disk, "4G"], check=True)
            print(degraded.send_monitor_command(f"drive_add 0 if=none,id=newdisk,file={new_disk}"))
            print(degraded.send_monitor_command("device_add virtio-blk-pci,drive=newdisk,bus=hotplug-port,serial=newdisk"))
            new = "/dev/disk/by-id/virtio-newdisk"
            degraded.wait_until_succeeds(f"test -b {new}", timeout=60)
            other = f"$(readlink -f /dev/disk/by-partlabel/disk-disk{present}-luks | sed 's/[0-9]*$//')"
            degraded.succeed(
                f"sgdisk --replicate={new} {other}",
                f"sgdisk --randomize-guids {new}",
                f"sgdisk --change-name=1:disk-disk{missing}-ESP --change-name=2:disk-disk{missing}-luks {new}",
                "udevadm settle",
                f"mkfs.vfat /dev/disk/by-partlabel/disk-disk{missing}-ESP",
                f"printf %s {shlex.quote(passphrase)} | cryptsetup luksFormat --batch-mode --iter-time=1 --key-file - /dev/disk/by-partlabel/disk-disk{missing}-luks",
                f"printf %s {shlex.quote(passphrase)} | cryptsetup open --allow-discards --key-file - /dev/disk/by-partlabel/disk-disk{missing}-luks cryptroot{missing}",
            )
            # The missing device is the devid that no present device has.
            shown = degraded.succeed("btrfs filesystem show /")
            print(shown)
            present_devids = {l.split()[1] for l in shown.splitlines() if l.split()[:1] == ["devid"] and "/dev/" in l}
            missing_devids = {"1", "2"} - present_devids
            assert len(missing_devids) == 1, f"devids present: {present_devids}"
            devid = missing_devids.pop()
            degraded.succeed(
                f"btrfs replace start -B {devid} /dev/mapper/cryptroot{missing} /",
                "btrfs balance start -dconvert=raid1,soft -mconvert=raid1,soft /",
            )
            degraded.succeed(
                "! btrfs filesystem show / | grep -i missing",
                "btrfs filesystem show / | grep -F 'Total devices 2'",
                "btrfs filesystem df / | grep -F 'Data, RAID1'",
                "! btrfs filesystem df / | grep -v GlobalReserve | grep -i single",
            )
        degraded.shutdown()

    with subtest("boot without disk1: it waits, btrfs-boot-degraded completes it; a new disk replaces disk1"):
        degraded_boot(1, replace=True)

    with subtest("boot without disk0, from disk1's signed ESP"):
        degraded_boot(0, replace=False)
  '';
}
