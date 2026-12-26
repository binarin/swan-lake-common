# Installs a system built on one of common's encrypted disk templates onto
# empty disks the way swan-lake's provision does through nixos-anywhere (disko
# with the passphrase file, then the initrd host key as an extra file, then
# nixos-install's bootloader step), and boots it under OVMF with a software
# TPM:
#   1. clevis is enabled with a JWE that no TPM opens, so the initrd falls back
#      to the passphrase, which the test types over the initrd's SSH, for
#      every LUKS device; ssh trusts the initrd by its host certificate alone;
#   2. on the running system the passphrase is sealed to PCR 7 with
#      `clevis encrypt tpm2`, the bootloader is reinstalled with
#      `switch-to-configuration boot`, and the next boot unlocks every
#      device without anyone typing;
#   3. with `degradedChecks`, the system then boots once without each disk in
#      turn, again unattended, from the remaining disks' ESPs, or with
#      `degradedInitrdCommands` run over the initrd's SSH once the remaining
#      disks are unlocked, for a layout whose root is mounted degraded by
#      hand. These boots run on throwaway overlays of the disks and a copy of
#      the firmware variables, so the disks never diverge.
# `disks` are the template's disko disks, in the order the VM attaches them;
# each has its LUKS partition named `luks`.
# The JWE is a path on the machine here, so that one system covers both boots;
# a machine that commits its JWE gives a path in its flake instead, which
# reaches the initrd through the same boot.initrd.secrets.
{
  pkgs,
  inputs,
  name,
  module,
  disks,
  # Shell commands that must succeed on the booted system after each boot
  # with all disks, checking its root filesystem.
  rootChecks,
  # A module added to the installed system.
  installedModule ? { },
  # Shell commands that must succeed after the enrolment step's bootloader
  # reinstall (switch-to-configuration boot, as an install, then an update).
  installChecks ? [ ],
  # Shell commands that must succeed on each degraded boot; when empty, there
  # are no degraded boots.
  degradedChecks ? [ ],
  # Shell commands that must succeed in the initrd of each degraded boot, run
  # over its SSH once the remaining disks' LUKS devices are open.
  degradedInitrdCommands ? [ ],
  # Shell commands that must succeed on each degraded boot once the missing
  # disk is plugged in again and its LUKS device, named in $reattached, is
  # opened with the TPM.
  reattachChecks ? [ ],
}:
let
  inherit (pkgs) lib;
  sshKeys = import (pkgs.path + "/nixos/tests/ssh-keys.nix") pkgs;
  qemu-common = import (pkgs.path + "/nixos/lib/qemu-common.nix") {
    inherit lib;
    inherit (pkgs) stdenv;
  };
  passphrase = "correct horse battery staple";
  jwe = "/etc/secrets/initrd/cryptroot.jwe";

  installed =
    (inputs.nixpkgs.lib.nixosSystem {
      modules = [
        inputs.nixpkgs.nixosModules.readOnlyPkgs
        module
        installedModule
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
            networking.hostName = "encrypted";

            # The installer's empty disks; the installed system finds its
            # partitions by label, so it boots from whatever the disks are called.
            disko.devices.disk = lib.listToAttrs (
              lib.imap0 (
                i: disk:
                lib.nameValuePair disk {
                  device = "/dev/vd${lib.elemAt letters (i + 1)}";
                  # Quick key derivation, for the test only.
                  content.partitions.luks.content.extraFormatArgs = [ "--iter-time=1" ];
                }
              ) disks
            );
            swanLake.encryptedRoot = {
              initrdSsh.authorizedKeys = [ sshKeys.snakeOilPublicKey ];
              # Of the snake-oil Ed25519 host key, for 127.0.0.1, signed by
              # the snake-oil ECDSA key as host CA.
              initrdSsh.hostCertificate = ./_test-initrd-host-cert.pub;
              clevisSecretFile = jwe;
            };

            boot.loader.systemd-boot.enable = true;
            # Both VMs mount the host's store, as disko's install tests do.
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
  letters = lib.stringToCharacters "abcdefghijklmnopqrstuvwxyz";
  luksDevices = installed.swanLake.encryptedRoot.luksDevices;
  partLabels = map (disk: "/dev/disk/by-partlabel/disk-${disk}-luks") disks;
  diskLuksDevices = map (
    disk: installed.disko.devices.disk.${disk}.content.partitions.luks.content.name
  ) disks;

  qemu = qemu-common.qemuBinary pkgs.qemu_test;
in
pkgs.testers.runNixOSTest {
  inherit name;

  nodes.installer = {
    virtualisation.emptyDiskImages = map (_: 4096) disks;
    virtualisation.memorySize = 2048;
    documentation.enable = false;
    nix.settings.substituters = lib.mkForce [ ];
    system.stateVersion = "26.05";
    # udev names an md array of the template (/dev/md/NAME) for disko.
    boot.swraid = lib.mkIf installed.boot.swraid.enable {
      enable = true;
      mdadmConf = "PROGRAM ${pkgs.coreutils}/bin/true";
    };
  };

  testScript = ''
    import os
    import shlex
    import shutil
    import socket
    import subprocess

    tmp = os.environ.get("NIX_BUILD_TOP", "/tmp")
    passphrase = ${builtins.toJSON passphrase}
    luks_devices = ${builtins.toJSON luksDevices}
    part_labels = ${builtins.toJSON partLabels}
    root_checks = ${builtins.toJSON rootChecks}
    install_checks = ${builtins.toJSON installChecks}
    degraded_checks = ${builtins.toJSON degradedChecks}
    degraded_initrd_commands = ${builtins.toJSON degradedInitrdCommands}
    reattach_checks = ${builtins.toJSON reattachChecks}
    disks = ${builtins.toJSON disks}
    disk_luks_devices = ${builtins.toJSON diskLuksDevices}

    installer.start()
    installer.wait_for_unit("multi-user.target")
    installer.succeed("udevadm settle")

    with subtest("format with the template, the passphrase in its install file"):
        installer.succeed(f"printf %s {shlex.quote(passphrase)} > ${installed.swanLake.encryptedRoot.installPassphraseFile}")
        installer.succeed("${diskoScript}")
        for device in luks_devices:
            installer.succeed(f"test -b /dev/mapper/{device}")
        installer.succeed("findmnt /mnt/boot")

    with subtest("install with the initrd host key and a JWE that no TPM opens"):
        installer.succeed(
            "install -d -m 700 /mnt/etc/secrets/initrd",
            "install -m 600 ${sshKeys.snakeOilEd25519PrivateKey} /mnt${installed.swanLake.encryptedRoot.initrdSsh.hostKey}",
            "echo not-a-jwe > /mnt${jwe}",
            "mkdir -p /mnt/nix/store",
            "mount --bind /nix/store /mnt/nix/store",
            "nix-store --load-db < ${closure}/registration",
            "touch /mnt/etc/NIXOS",
            "mkdir -p /mnt/nix/var/nix/profiles",
            "nix-env -p /mnt/nix/var/nix/profiles/system --set ${toplevel}",
            "NIXOS_INSTALL_BOOTLOADER=1 nixos-enter --root /mnt -- ${toplevel}/bin/switch-to-configuration boot",
        )
        installer.succeed("sync")
        installer.shutdown()

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]

    os.mkdir(f"{tmp}/swtpm")
    vars_file = f"{tmp}/OVMF_VARS.fd"
    shutil.copy("${pkgs.OVMFFull.variables}", vars_file)
    os.chmod(vars_file, 0o644)

    class Tpm:
        proc = None

        def start(self):
            if self.proc is not None and self.proc.poll() is None:
                return
            if os.path.exists(f"{tmp}/swtpm-sock"):
                os.unlink(f"{tmp}/swtpm-sock")
            self.proc = subprocess.Popen([
                "${pkgs.swtpm}/bin/swtpm", "socket",
                "--tpmstate", f"dir={tmp}/swtpm",
                "--ctrl", f"type=unixio,path={tmp}/swtpm-sock",
                "--tpm2",
            ])
            retry(lambda _: os.path.exists(f"{tmp}/swtpm-sock"))

    tpm = Tpm()

    # The installed system on the disks with these indices; `snapshot`
    # keeps its writes in throwaway overlays and adds a PCIe port for
    # plugging in a disk later.
    def make_machine(name, disk_indices, vars_file, snapshot=False):
        drive_args = []
        for i in disk_indices:
            drive_args += [
                f"-drive file={installer.state_dir}/empty{i}.qcow2,id=drive{i},if=none,werror=report"
                + (",snapshot=on" if snapshot else ""),
                f"-device virtio-blk-pci,drive=drive{i}",
            ]
        new_machine = create_machine(
            start_command=" ".join([
                "${qemu}",
                "-m 2048",
                "-virtfs local,path=/nix/store,security_model=none,mount_tag=nix-store",
                *drive_args,
                # OVMFFull has the TPM measurements; it needs SMM, so q35.
                "-machine q35,smm=on",
                "-global driver=cfi.pflash01,property=secure,value=on",
                "-drive if=pflash,format=raw,unit=0,readonly=on,file=${pkgs.OVMFFull.firmware}",
                f"-drive if=pflash,format=raw,unit=1,file={vars_file}",
                f"-chardev socket,id=chrtpm,path={tmp}/swtpm-sock",
                "-tpmdev emulator,id=tpm0,chardev=chrtpm",
                "-device tpm-tis,tpmdev=tpm0",
                f"-netdev user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:${toString installed.swanLake.encryptedRoot.initrdSsh.port}",
                "-device virtio-net-pci,netdev=net0",
                *(["-device pcie-root-port,id=reattach-port,bus=pcie.0,chassis=1"] if snapshot else []),
            ]),
            name=name,
        )
        driver.machines_qemu.append(new_machine)
        return new_machine

    machine = make_machine("encrypted", range(len(disks)), vars_file)

    client_key = f"{tmp}/id_ecdsa"
    shutil.copy("${sshKeys.snakeOilPrivateKey}", client_key)
    os.chmod(client_key, 0o600)
    # The initrd is trusted only by its host certificate.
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
        return subprocess.run(
            args + ["root@127.0.0.1", command],
            input=stdin, capture_output=True, text=True, timeout=60,
        )

    with subtest("first boot: clevis fails, two wrong and then the right passphrase over initrd SSH"):
        tpm.start()
        machine.start()
        retry(lambda _: initrd_ssh("test -e /etc/initrd-release").returncode == 0, timeout_seconds=300)
        # The initrd has a shell and systemd, but no grep.
        def pending_asks():
            result = initrd_ssh("for f in /run/systemd/ask-password/ask.*; do test -e \"$f\" && echo \"$f\"; done; true")
            return set(result.stdout.split()) if result.returncode == 0 else set()

        # The agent asks once for each device waiting, and may meet the ask
        # of a device that a wrong answer just made ask again: one line more
        # than there are devices. It reads them one by one from the terminal
        # and leaves the rest unread when no ask is left.
        def answer(text):
            lines = (text + "\n") * (len(luks_devices) + 1)
            result = initrd_ssh("systemd-tty-ask-password-agent --query", stdin=lines, tty=True)
            print(result.stdout, result.stderr)

        retry(lambda _: len(pending_asks()) == len(luks_devices), timeout_seconds=120)
        for device in luks_devices:
            result = initrd_ssh(f"systemctl is-failed cryptsetup-clevis-{device}.service")
            assert result.stdout.strip() == "failed", f"clevis did not fail for {device}: {result.stdout!r} {result.stderr!r}"
        result = initrd_ssh("cat /etc/crypttab")
        for device in luks_devices:
            line = next((l for l in result.stdout.splitlines() if l.split()[:1] == [device]), "")
            assert "tries=0" in line, f"crypttab without tries=0 for {device}: {result.stdout!r}"
        # The clevis key file and two typos would use up the default 3 tries.
        for attempt in range(2):
            asks = pending_asks()
            answer(f"wrong {attempt} " + passphrase)
            retry(lambda _: len(pending_asks() - asks) == len(luks_devices), timeout_seconds=120)
        answer(passphrase)
        machine.wait_for_unit("multi-user.target")
        for command in root_checks:
            machine.succeed(command)

    with subtest("enrol the TPM on PCR 7 and reinstall the bootloader"):
        machine.succeed(
            f"printf %s {shlex.quote(passphrase)}"
            " | clevis encrypt tpm2 '{\"pcr_bank\":\"sha256\",\"pcr_ids\":\"7\"}' > ${jwe}"
        )
        for part_label in part_labels:
            machine.succeed(
                "clevis decrypt < ${jwe}"
                f" | cryptsetup open --test-passphrase --key-file - {part_label}"
            )
        # The bootloader install of `switch-to-configuration boot`, which
        # rewrites the initrd on the ESP with the secrets appended from the
        # root and then runs the bootloader's extraInstallCommands. nix-env,
        # which lists the generations, cannot open the 9p store as a local
        # store; the dummy store is enough for reading the profile links.
        # First as a fresh install (NIXOS_INSTALL_BOOTLOADER=1), which, unlike
        # the installer's, here runs with UEFI variables, as provision's does;
        # then as an update, as later rebuilds run it.
        # The one boot entry, whatever systemd-boot's installer calls it.
        def initrd_sum():
            entry = machine.succeed("ls /boot/loader/entries/*.conf").split()
            assert len(entry) == 1, f"expected one boot entry: {entry!r}"
            return machine.succeed(f"sha256sum /boot$(awk '$1 == \"initrd\" {{ print $2 }}' {entry[0]}) | cut -d ' ' -f 1")
        # The fresh install runs without udev's database, as nixos-enter's
        # fresh /run has none during provisioning.
        old_initrd = initrd_sum()
        for install_bootloader, wrap in [
            ("1", "unshare --mount sh -c 'mount -t tmpfs none /run/udev && exec \"$0\" \"$@\"'"),
            ("", ""),
        ]:
            machine.succeed(
                f"NIXOS_INSTALL_BOOTLOADER={install_bootloader} NIX_REMOTE=dummy://"
                f" {wrap} ${toplevel}/bin/switch-to-configuration boot"
            )
            for command in install_checks:
                machine.succeed(command)
        assert initrd_sum() != old_initrd, "the initrd on the ESP is not rewritten with the new JWE"
        machine.succeed("sync")
        machine.shutdown()

    with subtest("second boot: the TPM unlocks"):
        tpm.start()
        machine.start()
        machine.wait_for_unit("multi-user.target")
        for command in root_checks:
            machine.succeed(command)
        for device in luks_devices:
            machine.succeed(f"journalctl -b -u cryptsetup-clevis-{device}.service | grep -F 'Finished'")
        machine.fail("journalctl -b | grep -F 'Failed to activate with key file'")
        machine.shutdown()

    # The last disk missing first, so that the first disk's ESP boots it.
    for missing in reversed(range(len(disks)) if degraded_checks else []):
        missing_device = disk_luks_devices[missing]
        present = [i for i in range(len(disks)) if i != missing]
        with subtest(f"boot without {disks[missing]}: the TPM unlocks the rest, from their ESP"):
            degraded_vars = f"{tmp}/OVMF_VARS-without-{disks[missing]}.fd"
            shutil.copy(vars_file, degraded_vars)
            degraded = make_machine(f"without-{disks[missing]}", present, degraded_vars, snapshot=True)
            tpm.start()
            degraded.start()
            if degraded_initrd_commands:
                opened = " && ".join(f"test -b /dev/mapper/{disk_luks_devices[i]}" for i in present)
                retry(
                    lambda _: initrd_ssh(f"test -e /etc/initrd-release && {opened}").returncode == 0,
                    timeout_seconds=300,
                )
                for command in degraded_initrd_commands:
                    result = initrd_ssh(command)
                    print(result.stdout, result.stderr)
                    assert result.returncode == 0, f"in the initrd: {command!r} failed"
            degraded.wait_for_unit("multi-user.target")
            for i in present:
                degraded.succeed(
                    f"test -b /dev/mapper/{disk_luks_devices[i]}",
                    f"journalctl -b -u cryptsetup-clevis-{disk_luks_devices[i]}.service | grep -F 'Finished'",
                )
            degraded.fail(f"test -e /dev/mapper/{missing_device}")
            degraded.fail("journalctl -b | grep -F 'Failed to activate with key file'")
            # systemd-boot's LoaderDevicePartUUID: the ESP it was started from.
            loader_partuuid = degraded.succeed(
                "tail -c +5 /sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
                " | tr -d '\\0' | tr '[:upper:]' '[:lower:]'"
            ).strip()
            present_esps = [
                degraded.succeed(f"blkid -s PARTUUID -o value /dev/disk/by-partlabel/disk-{disks[i]}-ESP").strip()
                for i in present
            ]
            assert loader_partuuid in present_esps, f"booted from {loader_partuuid!r}, not from {present_esps!r}"
            for command in degraded_checks:
                degraded.succeed(command)
            if reattach_checks:
                print(degraded.send_monitor_command(
                    f"drive_add 0 if=none,id=reattached,file={installer.state_dir}/empty{missing}.qcow2,snapshot=on"
                ))
                print(degraded.send_monitor_command("device_add virtio-blk-pci,drive=reattached,bus=reattach-port"))
                degraded.wait_until_succeeds(f"test -b {part_labels[missing]}", timeout=60)
                degraded.succeed(
                    "clevis decrypt < ${jwe}"
                    f" | cryptsetup open --allow-discards --key-file - {part_labels[missing]} {missing_device}"
                )
                for command in reattach_checks:
                    degraded.succeed(f"reattached=/dev/mapper/{missing_device}; {command}")
            degraded.shutdown()
  '';
}
