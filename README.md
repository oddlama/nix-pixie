[📦 Installation](#-installation) | [🧭 Usage](#-usage) | [🔐 Security](#-security)

## 🧚 nix-pixie

nix-pixie is like
[magic-wormhole](https://github.com/magic-wormhole/magic-wormhole) but for
setting up NixOS machines, and you can integrate it into your existing
configuration. You basically boot the ISO image from this repository, the new
machine shows a pairing code like `482913-acid-acorn-acre`. On any other
machine that has access to your config repo, you just run the nix-pixie
controller with that code, approve the machine and its disks, and it sets up
the target machine without any further interaction from your side.

It finds the target machine by itself and connects to it with
[iroh](https://github.com/n0-computer/iroh), authenticated by the code through
SPAKE2, so it works without SSH access, and even behind CG-NAT or a firewall.
This can also automate all the things that traditionally require multiple
steps, like secret rekeying, host keys, disk encryption passwords, hardware
reports or anything else you need via hooks. Finally, it pushes the target
system directly to the disk, so this also works on target devices with low RAM.

It is agnostic to the way you normally deploy machines and is specifically
meant as a tool for initial deployments.

- 🥚 **Solves the chicken-and-egg problem** of the initial setup: a host's secrets need its host key, which requires rekeying after the first boot or provisioning the key out of band. nix-pixie does either before the one and only build
- 🔢 **Single SPAKE2 code** to pair and set up a machine
- 🔍 **Finds the target** by itself on your network, over a direct cable without DHCP, or on another network through an [iroh](https://github.com/n0-computer/iroh) relay
- 🪝 **Automates multi-step setup** which can include formatting disks, transferring host keys, rekeying secrets, running nixos-facter, ...
- 🚚 **Straight to ~~jail~~ disk**, never pushes a system closure to RAM so you can directly install the final system configuration
- ✈️ **Works airgapped**, as the target needs neither the internet nor a binary cache

## 📦 Installation

You need a flake with the `nixosConfigurations` you want to install (no flake?
see below), and each of them must describe its disks with
[disko](https://github.com/nix-community/disko). nix-pixie then needs to know a
few things about your machines, which you expose as a `pixie` output.

1. Add nix-pixie as an input to your flake
   ```nix
   inputs.nix-pixie.url = "github:oddlama/nix-pixie";
   ```
2. Describe each machine's disks with disko, as you would for any disko-based
   install. The simplest is to name the disk by its id:
   ```nix
   # hosts/web1/default.nix
   disko.devices.disk.main = {
     device = "/dev/disk/by-id/nvme-Samsung_SSD_990_PRO_1TB_S6Z1NJ0W123456";
     type = "disk";
     content = { /* your partitions */ };
   };
   ```
   Don't know the id yet? nix-pixie can let you pick the disk during the
   install instead, see [Disks](#disks).
3. Add the `pixie` output. Every configuration is a machine nix-pixie can
   install, and all options are optional: `defaults` set them for every
   machine (by its name), `machines.<name>` for one of them, winning over the
   defaults.
   ```nix
   pixie = nix-pixie.lib.mkPixie {
     inherit (self) nixosConfigurations;
     config = {
       # Generate each machine's SSH host key before the build, see Host keys below
       defaults = { name, ... }: {
         hostKey.mode = "pull";
         hostKey.publicKeyPath = "hosts/${name}/host.pub";
       };
       # Just for web1: pre-selects it for the target with this MAC address
       machines.web1.match.mac = [ "9c:6b:00:12:34:56" ];
       # A configuration that isn't for installing
       machines.my-iso.enable = false;
     };
   };
   ```
4. Get the installer and write it to a USB stick. Every
   [release](https://github.com/oddlama/nix-pixie/releases) has ISOs for
   x86_64 and aarch64 attached, built by GitHub Actions from the release's
   tag. Check that, or build the ISO yourself:
   ```sh
   gh attestation verify nix-pixie-installer-*.iso --repo oddlama/nix-pixie
   # or
   nix build github:oddlama/nix-pixie#installer-iso # result/iso/*.iso

   sudo cp nix-pixie-installer-*.iso /dev/sdX # your USB stick
   ```
5. Optionally, set up hooks to automate the rest of your flow, see [Hooks](#hooks).

**Update the controller and installer together.** Protocol 3 adds disk
identities and checks for lost command output. An older image can't pair with
this controller. For reproducible deployments use the same release tag for
both, including when you run the controller with `nix run`.

There is no binary cache yet, so the first `nix build` and `nix run` compile
nix-pixie, which takes a few minutes. `nix flake check` will warn you about the
unknown output `pixie`, which is harmless.

<details>
<summary>Example with flake-parts</summary>

The flake-parts module has the same options and creates the `pixie` output for
you:

```nix
{
  inputs.flake-parts.url = "github:hercules-ci/flake-parts";
  inputs.nix-pixie.url = "github:oddlama/nix-pixie";
  # ...
  outputs = inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.nix-pixie.flakeModules.default ];
      pixie.defaults = { name, ... }: {
        hostKey.mode = "pull";
        hostKey.publicKeyPath = "hosts/${name}/host.pub";
      };
    };
}
```

</details>

<details>
<summary>Without flakes</summary>

nix-pixie reads your machines from a flake, but your repository doesn't have
to be built around one. If you pin your dependencies with
[npins](https://github.com/andir/npins) or [niv](https://github.com/nmattia/niv),
a small `flake.nix` next to your existing entry point is enough, which hands
your configurations to nix-pixie:

```nix
{
  inputs.nix-pixie.url = "github:oddlama/nix-pixie";
  outputs = { self, nix-pixie }: {
    # Your existing configurations, e.g. `{ web1 = import ./hosts/web1 { ... }; }`,
    # given nix-pixie for its helpers
    nixosConfigurations = import ./configurations.nix { inherit nix-pixie; };
    pixie = nix-pixie.lib.mkPixie { inherit (self) nixosConfigurations; };
  };
}
```

A flake only sees files that git knows about, so `git add flake.nix`. Hooks
are packages of a flake, so expose them from this one if you use any. Your
configurations must evaluate without `<nixpkgs>` or `builtins.currentSystem`,
which npins and niv don't need since they pin with hashes. You don't have to
enable flakes in your `nix.conf` either: the controller enables what it needs
for its own calls to Nix, so this is all it takes to run it:

```sh
nix --extra-experimental-features 'nix-command flakes' run github:oddlama/nix-pixie -- controller install --machine web1 --code …
```

</details>

<details>
<summary>Using your own installer image</summary>

The ISO is the minimal NixOS installer plus `nixosModules.installer`, which
runs the agent and brings up wired networking. You can add that module to any
live system of your own, for example to set a relay or to add drivers:

```nix
packages.x86_64-linux.installer =
  (nixpkgs.lib.nixosSystem {
    modules = [
      "${nixpkgs}/nixos/modules/installer/cd-dvd/installation-cd-minimal.nix"
      nix-pixie.nixosModules.installer
      {
        nixpkgs.hostPlatform = "x86_64-linux";
        services.nix-pixie-agent.relay.urls = [ "https://relay.example.org" ];
      }
    ];
  }).config.system.build.isoImage;
```

</details>

## 🧭 Usage

Boot the target from the installer and plug it into your network. After a few
seconds its screen shows a code:

```
Pairing code:  482913-acid-acorn-acre
```

The screen also says whether the target reaches its relay and what happens
during the install. Alt+F2 gets you a shell, and kernel messages are on tty12.

Now run the controller in your flake's repository, on your own machine and as
your normal user:

```console
$ nix run github:oddlama/nix-pixie -- controller install --machine web1 --code 482913-acid-acorn-acre
```

Leave out `--code` to type it in when it is needed, with Tab completing the
words. That also keeps the code out of your shell's history and the process
list.

From here on it runs by itself, apart from approving the machine and the disks
it erases, and leaves you with a fully set up machine. The steps happening in
between are:

1. **Pairing.** The controller looks for a target that shows this code, on your
   network and at a relay. Both sides then prove to each other that they know
   the code, without ever sending it. A wrong code gives an attacker nothing to
   work with, see [Security](#-security).
2. **Approval.** The target sends its inventory and you decide whether that is
   the machine you meant. Up to here it has received nothing from you.
3. **Preparation.** The disks are chosen, the host key is generated, your hooks
   run and the system is built. nix-pixie hasn't formatted anything yet, but
   repository writes, `git add` and hook side effects are **not rolled back**
   if the install fails or you decline. Start with a clean checkout.
4. **Erasing.** Review the selected disks and detected signatures, and confirm
   with a `y`. The target checks the disks again before running disko.
5. **Installing.** disko formats, the system is copied into the new `/nix/store`
   and `nixos-install` sets up the boot loader.
6. **First boot.** The target reboots. If your configuration runs an SSH
   server, the default check asks it for its ed25519 host key every 30 seconds
   (`--boot-check-interval`), or right away when you press Enter, and checks
   that it is the right one.

- **`--machine`** can be left out for machines with `match.mac` or
  `match.dmiSerial` set, which pre-select the machine for a target that has
  them. With it, your configuration and hooks are checked before pairing, so a
  mistake doesn't cost you the code.
- **For scripts:** the result is printed as one JSON object on stdout,
  everything else goes to stderr. `--yes` approves the target and formats empty
  disks, `--wipe` also erases disks that hold data, and `--then poweroff` or
  `--then stay` replace the reboot. For unattended installs, supply the code
  and secrets up front and redirect stdin from `/dev/null`. `--yes` alone
  doesn't disable interactive retries when stdin is a terminal.
- **Output:** on a live terminal, messages scroll above the prompt. Your
  answer and cursor stay in place, including when you type a pairing code.
  Passphrases aren't echoed. While a hook owns the terminal, or a prompt
  can't be redrawn (`TERM=dumb`), controller messages wait until it's done.
  Redirect stderr for a plain log with one line per step and Nix's own
  output. `NO_COLOR` turns off colours, and `RUST_LOG=nix_pixie=debug` shows
  more of what happens.
- **Interruptions:** after approval, a lost connection normally triggers a
  reconnect after about 30 seconds. The controller tries for up to 10 minutes.
  The target finishes its current operation; interrupted copies restart,
  skipping what already arrived. A `target exec` whose output was lost fails
  explicitly, even if the program itself succeeded. Check its side effects
  before rerunning a hook. Stopping the controller ends the session rather
  than saving it for another controller process. If a network change leaves
  the UDP control socket closed, the agent tries to reclaim its original port
  while waiting for the controller. It can't take the port from another process.
- **Just looking:** `nix-pixie controller pair --code …` prints the inventory
  without installing. Approval also synchronizes the target's clock. With
  `--flake`, a selected machine's facter policy applies, including writing a
  missing report. Pairing has no device ID for `{id}` paths.

### Finding the target

A target announces itself in several ways and the controller automatically finds it:

- **On the same network** through mDNS and broadcast probes. This works through
  the default NixOS firewall on your machine.
- **Over a direct cable** between the two machines, without any DHCP server,
  using IPv6 link-local addresses.
- **On another network**, through a relay. While the target shows a code it
  also waits at a relay server under a name derived from the first part of the
  code (`482913`), and that is where the controller asks for it. Neither side
  needs an open port or a public address for this. Once they know each other
  they try to punch a direct connection through NATs and firewalls. If that
  fails, the install goes through the relay, which works but is slow. The
  target's screen says whether it reaches its relay, and when that changes.

By default the relays are the public ones run by [n0](https://n0.computer), the
makers of [iroh](https://github.com/n0-computer/iroh), which nix-pixie uses for
its connections. They can't read anything that goes through them, but they do
see who talks to whom. You can use your own instead (nixpkgs has `iroh-relay`)
or none at all:

- **Your own relay:** `--relay https://relay.example.org` on the controller,
  and `services.nix-pixie-agent.relay.urls` in the installer image. Both sides
  need the same one, so the target shows the flag next to its code. On a
  running target, type `relay https://relay.example.org` on its screen, or run
  `pixie relay https://relay.example.org` in a shell there. It shows a new code
  and keeps the relay until it reboots; `relay off` leaves only the local
  network, `relay n0` takes n0's relays, and `relay default` goes back.
- **No relay:** `--no-relay` and `services.nix-pixie-agent.relay.enable = false`.
  The code gets shorter (`42-acid-acorn-acre`) and only finds targets on your
  network.
- **A known address:** `--target HOST` asks that host instead of searching,
  for targets you can reach but which aren't on your network. This uses no
  relay either and needs UDP ports 47011 and 47012 to get to the target. On a
  direct link (a cable, a USB network gadget) give the link-local address with
  its interface: `--target 'fe80::2%usb0'`.

<details>
<summary>A direct cable and NetworkManager</summary>

NetworkManager's default profile waits for DHCP on a cable, gives up after 45
seconds and takes the link-local address away for a moment, again and again.
Each time, a running install can lose its connection and has to wait for it to
come back. Our installer prevents this by itself: on a
cable where nobody hands out addresses or advertises a router, it sends router
advertisements (as no router, and without any prefix), and that is all
NetworkManager needs to keep the link up.

With the agent package on another live system, tell NetworkManager on your
machine that link-local is all there is:

```sh
nmcli connection modify "Wired connection 1" ipv4.method disabled ipv6.method link-local
```

</details>

### Disks

nix-pixie formats the disks your configuration describes in
`disko.devices.disk`. Each disk's `device` says which of the target's disks it
is, in one of three ways:

| `device` | Mode | What happens |
| --- | --- | --- |
| `"/dev/disk/by-id/nvme-…"` or `"/dev/<kernel-name>"` | fixed | The disk must exist on the target. Prefer a stable by-id path. |
| `nix-pixie.lib.pinnedDisk ./disks.json "main"` | pinned | You pick the disk during the first install, and nix-pixie writes its `/dev/disk/by-id/…` path into `disks.json` for you. Later installs use that disk. |
| `"/dev/disk/by-pixie/main"` | agnostic | You pick a disk on every install and nothing is recorded, so one configuration can install many machines. |

For a fixed disk, `nix-pixie controller pair --code …` tells you the ids: it
prints the target's inventory as JSON, with each disk's `by_id` names.

**Pinned** mode also needs to know where `disks.json` goes, relative to your
flake:

```nix
# In the pixie config
machines.web1.disks.file = "hosts/web1/disks.json";

# hosts/web1/default.nix
disko.devices.disk.main = {
  device = nix-pixie.lib.pinnedDisk ./disks.json "main";
  type = "disk";
  content = { /* ... */ };
};
```

You don't create `disks.json`. Until it exists, `pinnedDisk` returns a
placeholder, so your configuration evaluates and builds anyway. During the
first install, right after you picked the disk and before anything is built,
nix-pixie writes the file and `git add`s it, so the build already uses the
recorded disk:

```json
{
  "main": "/dev/disk/by-id/nvme-Samsung_SSD_990_PRO_1TB_S6Z1NJ0W123456"
}
```

It is JSON rather than Nix because nix-pixie writes it: plain data that
`pinnedDisk` reads with `lib.importJSON`, so nix-pixie never generates Nix code
in your repository. The facter report works the same way.

**Agnostic** mode also needs `nix-pixie.nixosModules.default` in the
configuration. During the install the chosen disk is linked at
`/dev/disk/by-pixie/main`, and some options keep using that path afterwards:
GRUB on a BIOS machine installs itself there on every rebuild. The module
recreates the link on the installed system, recognising the disk by the
partition labels disko gave it (so the disk needs a GPT). nix-pixie refuses an
agnostic configuration without the module before it erases anything. Fixed
and pinned disks don't need the module.

A recorded disk that is missing is **never** replaced automatically, not even
with `--yes --wipe`. To replace one deliberately, name the replacement with
`--disk main=…`. If Nix didn't see all the pins in `disks.json` (for example,
the file isn't tracked by Git), nix-pixie stops rather than overwriting them.
Review the file and `git add` it before retrying.

For an unassigned role, if exactly one disk is free for the last open role, it
is taken. Otherwise nix-pixie asks, or you pass `--disk main=nvme0n1` (a kernel name, a
`/dev/disk/by-id` name or a serial number). Disks that are in use, like the
installer's own USB stick, aren't offered. The exception is an exact match for
a disk and mounts left by a successful disko run during this installer boot.
After a partially failed disko run, unmount the leftovers or reboot the installer.

**GRUB also writes to disks.** Every disk named by `boot.loader.grub.devices`
including those in `boot.loader.grub.mirroredBoots` must be among the selected
installation disks. Check for stale GRUB settings when reusing a configuration.
`nodev` doesn't name a disk and is allowed. The agent checks disk identity and
role links again before installing the boot loader.

The agent needs Linux disk sequence numbers and an `lsblk` that reports
`DISK-SEQ` (included in the installer). It compares the paired disk identity,
size, partitions, filesystem signatures and mounts again just before formatting.
**Empty means no recognised layout or signatures**, not that every byte is zero.
Don't rely on this check to protect raw data. Don't hot-swap media during an install.

nix-pixie writes the declared data files (disk pins, public host key and
facter report) and any encrypted hook outputs into the checkout. It runs
`git add` on the individual paths, never `git commit`. Use real directories
and files, not symlinks. Repository writes need Linux `openat2` and `/proc`.
Treat hooks and the checkout as trusted: hooks run as your user, and arbitrary
NixOS activation scripts are not constrained by the disk plan.

### Host keys

A machine's SSH host key usually is the identity its secrets are encrypted for,
which is a chicken-and-egg problem if the key only appears on first boot. So
nix-pixie can settle the key before anything is built:

- **`hostKey.mode = "pull"`:** the target generates the key right after you
  approved it. The public half is written to `hostKey.publicKeyPath` in your
  repository, the private half never leaves the target and is moved onto the
  installed system.
- **`"push"`:** a [hook](#hooks) provides the private key, for hosts whose key
  already exists somewhere.
- **`"none"`** (default): the installed system generates its key on first boot,
  like any NixOS does.

In all cases the key ends up where your configuration's
`services.openssh.hostKeys` says. With impermanence, name the path on the
persistent filesystem there (`/persist/etc/ssh/ssh_host_ed25519_key`): a path
the installed system bind-mounts another directory over, or keeps in memory
(a tmpfs root), is refused before anything is erased, since the key written
there would be hidden or gone at the first boot. After the reboot, the
controller compares what the machine presents over SSH with what was
installed. With `none` it can only tell you the new key.

With [agenix-rekey](https://github.com/oddlama/agenix-rekey), this works by having
a hook that rekeys after the key was pulled and before the build:

```nix
# In the pixie config. Runs `agenix rekey --add-to-git` from your flake's
# `agenix-rekey` package.
hooks.rekey = nix-pixie.lib.hooks.agenixRekey { };

# In the host's configuration. Falls back to agenix-rekey's dummy key
# until the first install recorded the real one.
age.rekey.hostPubkey = nix-pixie.lib.agenixRekey.hostPubkey ./host.pub;
```

With [sops-nix](https://github.com/Mic92/sops-nix), the host decrypts its
secrets with an age key derived from its SSH host key, which is what sops-nix
does by default. A hook converts the pulled key, puts it into `.sops.yaml` and
re-encrypts the machine's secrets for it. Give the machine a line in
`.sops.yaml` with any age key (e.g. from `age-keygen`) until its first install:

```yaml
keys:
  - &admin age1...
  - &web1 age1... # replaced by the hook
creation_rules:
  - path_regex: hosts/web1/secrets\.yaml$
    key_groups:
      - age:
          - *admin
          - *web1
```

```nix
# In the pixie config
hooks.sops = {
  command = "sops-rekey";
  after = [ "host-key" ];
  before = [ "build" ];
};

# In your flake's packages. Adapt the paths to your layout.
packages.sops-rekey = pkgs.writeShellApplication {
  name = "sops-rekey";
  runtimeInputs = [ pkgs.jq pkgs.ssh-to-age pkgs.sops pkgs.gnused pkgs.git ];
  text = ''
    machine=$(jq -r .machine "$PIXIE_CONTEXT")
    key=$(jq -r .hostKey "$PIXIE_CONTEXT" | ssh-to-age)
    sed -i "s|^\( *- &$machine \).*|\1$key|" .sops.yaml
    sops updatekeys --yes "hosts/$machine/secrets.yaml"
    git add .sops.yaml "hosts/$machine/secrets.yaml"
  '';
};
```

`sops updatekeys` decrypts with your own key, so a YubiKey prompt works here
too.

### Hooks

Hooks are programs from your flake which the controller runs on your machine,
in your repository, at a point of the install that you choose. They are how
secrets get in and how you do whatever nix-pixie doesn't know about.

```nix
pixie = nix-pixie.lib.mkPixie {
  inherit (self) nixosConfigurations;
  config = {
    # For every machine
    hooks.disk-key = {
      command = "disk-key"; # packages.<system>.disk-key of this flake
      before = [ "build" ];
    };
    # Just for this one
    machines.web1.hooks.notify = {
      command = "notify";
      after = [ "boot" ];
    };
  };
};
```

`after` and `before` refer to other hooks or to the steps of the install:
`approve`, `facter`, `host-key`, `disks`, `build`, `format`, `copy`, `install`,
`secure-boot`, `finish` and `boot`. A hook runs as early as that allows, with
your terminal attached, so it can ask for a YubiKey touch. Cancelling a hook
stops its local process group, not programs that detached from that group or
work already started on the target. Have hooks wait for their children and
check for side effects before retrying.

- **`$PIXIE_CONTEXT`** is a JSON file with what is known so far: the machine,
  the target's inventory, the pulled host key, the chosen disks, the built
  system, the install's `id`, and the `outputs` of earlier hooks.
- **`$PIXIE_OUT/files/<path>`** is copied to `<path>` on the installed system,
  owned by root and with the mode you gave it. Paths the installed system
  bind-mounts another directory over (impermanence's `directories`) or keeps
  in memory are refused, with the path to write instead: the file would be
  hidden or gone at the first boot. Single files that impermanence links or
  mounts from a service of its own (its `files`) can't be told apart, so
  write those to the persistent path yourself.
- **`$PIXIE_OUT/files.json`** gives files a mode and an owner, and creates
  directories: `{ "/var/lib/sbctl": { "mode": "0700" }, "/var/lib/foo/id":
  { "user": "foo", "group": 0 } }`. Users and groups are numbers, or names,
  which exist once the system is installed (in hooks after `install`).
- **`$PIXIE_OUT/disk-keys/<path>`** is a key that disko will read at `<path>`
  on the target, see below.
- **`$PIXIE_OUT/host-key`** is the private host key in push mode.
- **`$PIXIE_OUT/context.json`** goes to later hooks as `outputs.<hook>` in their
  `$PIXIE_CONTEXT`, and into the result.
- **`$PIXIE_OUT/encrypted/<path>`** goes into your repository at `<path>`,
  encrypted with age to the machine's `secrets.recipients` (age or SSH public
  keys), e.g. a recovery key.
- **`$PIXIE_OUT/id`** is the install's id (see [Many devices, one
  configuration](#many-devices-one-configuration)).
- **`"$PIXIE" target exec -- PROGRAM ARGS...`** runs a program on the target,
  from `approve` until `finish`, with `--chroot` inside the installed system
  (from `install` on). Its output and exit code come back to your hook, as if
  it ran locally. `--stdin` passes your hook's stdin on, e.g. a key.

`$PIXIE_OUT` is a private directory on tmpfs or ramfs (`$XDG_RUNTIME_DIR`,
`/run/user/<uid>` or `/dev/shm`), cleaned up after each attempt. If you need
to prevent secrets from reaching persistent storage, use encrypted swap or
no swap on machines handling them: tmpfs can be swapped out.

Programs on the target must be files in the Nix store, like
`${pkgs.sbctl}/bin/sbctl`, built for the target: for a device of another
architecture take them from its configuration's packages
(`self.nixosConfigurations.<name>.pkgs.sbctl`). nix-pixie copies them there with their closure and
runs them without a shell, without input and with nothing of the installer's
environment (`PATH` leads nowhere). So a program behaves the same on every
target, and whatever it needs comes with it:

```nix
packages.on-target = pkgs.writeShellApplication {
  name = "on-target";
  text = ''
    # On the installer: the firmware's Secure Boot state
    "$PIXIE" target exec -- ${pkgs.sbctl}/bin/sbctl status
    # Inside the installed system (a hook after `install`)
    "$PIXIE" target exec --chroot -- ${pkgs.coreutils}/bin/install -d -m 700 /var/lib/backup
  '';
};
```

All hooks are built once before any of them runs (with `--machine` even before
pairing), so a hook can't change what the others do.

When a hook fails, say after a mistyped YubiKey PIN, you are asked whether to
run it again, with a fresh `$PIXIE_OUT`. The same goes for evaluating and
building your configuration, so you can fix a typo or a missing `git add` in
another terminal without pairing again. Every build, including the first one
after hooks, must still match the planned disks, mounts, boot loader, platform
and SSH server. If any change, restore the settings or restart the installation.
Without a terminal, the first failure aborts the install.

### Encrypted disks

disko reads the keys for LUKS and ZFS from files on the target, and nix-pixie
puts them there. They come from a hook, and whatever no hook provided is asked
for on your terminal.

```nix
# The file must be under /tmp or /run, which the installer keeps in RAM
disko.devices.disk.main.content.partitions.root.content = {
  type = "luks";
  name = "cryptroot";
  passwordFile = "/tmp/secret.key";
  content = { /* ... */ };
};
```

```nix
packages.disk-key = pkgs.writeShellApplication {
  name = "disk-key";
  runtimeInputs = [ pkgs.jq pkgs.pass ];
  text = ''
    mkdir -p "$PIXIE_OUT/disk-keys/tmp"
    pass show "disks/$(jq -r .machine "$PIXIE_CONTEXT")" > "$PIXIE_OUT/disk-keys/tmp/secret.key"
  '';
};
```

The keys are sent over the encrypted channel and only ever written to RAM on
the target. They stay there for hooks after `install` (listed in
`$PIXIE_CONTEXT` as `diskKeys`), to enroll another way to unlock, say:
`"$PIXIE" target exec -- ${pkgs.cryptsetup}/bin/cryptsetup luksAddKey
--key-file /tmp/secret.key ...` (not `--chroot`, whose `/tmp` is the installed
system's). When the target finishes, they are overwritten and deleted. Options
that would make disko ask
on a terminal (`askPassword`, ZFS `keylocation = "prompt"`) are refused
before anything is erased, with a hint on what to use instead. For ZFS that is
to create the dataset with `keylocation = "file:///tmp/secret.key"` and to
switch it back with `postCreateHook = "zfs set keylocation=prompt <dataset>"`.

### Secure Boot

nix-pixie installs systems that boot with
[lanzaboote](https://github.com/nix-community/lanzaboote). The easiest way lets
the machine make its own keys and enroll them by itself, so they never leave
it:

```nix
boot.lanzaboote = {
  enable = true;
  pkiBundle = "/var/lib/sbctl";
  autoGenerateKeys.enable = true;
  autoEnrollKeys = {
    enable = true;
    autoReboot = true;
  };
};
# For the boot entry nix-pixie makes, since lanzaboote makes none.
boot.loader.efi.canTouchEfiVariables = true;
```

Keys can only be enrolled while the firmware is in Setup Mode, that is without
any Secure Boot keys. So before you boot the installer, clear them in the
firmware settings (look for "Reset to Setup Mode" or "Delete all keys"). That
also turns Secure Boot off, which the installer needs since it isn't signed.
The controller checks this before it erases anything. Microsoft's keys are
enrolled as well, because the firmware of some graphics and network cards is
signed with them (`autoEnrollKeys.includeMicrosoftKeys`).

During the install, right after the boot loader (step `secure-boot`),
nix-pixie runs lanzaboote's own units inside the installed system, as its
first boot would: `generate-sb-keys` makes the keys there, and
`prepare-sb-auto-enroll` stages them on the ESP for systemd-boot, with the
options you set, and signs what is there. The controller builds what runs them
from your configuration, which needs nothing of nix-pixie for it. On the first
boot, systemd-boot enrolls the keys and restarts once, before Linux starts. So
the installed system starts with Secure Boot on from its first boot, and a
disk that asks for a passphrase or a security key's PIN asks once, from a
verified initrd. If lanzaboote's units fail, so does the install, with what
they said, and nothing they made is left behind.

The keys are made below `pkiBundle`, so it has to be on a filesystem the
install writes to. With impermanence, point it at the persistent path itself
(`pkiBundle = "/persist/var/lib/sbctl"`) rather than bind-mounting that over
`/var/lib/sbctl`: keys made below the bind mount would be hidden at the first
boot, so the controller refuses that before it erases anything.

`secureBoot.prepareKeys = "first-boot"` on a machine leaves the keys to its
first boot, as lanzaboote alone does: that boot makes and stages them, and
reboots for systemd-boot to enroll them. Until Linux has started once, the
firmware then holds no keys, so the unsigned installer still boots should
that first boot fail; keys staged during the install are enrolled before
Linux starts, so after a failed first boot the firmware's keys have to be
cleared again for the installer (with Microsoft's keys enrolled, another
distribution's signed rescue medium boots all the same).

lanzaboote adds no boot entry to the firmware, so nix-pixie does: "Linux Boot
Manager", first in the boot order, as systemd-boot itself would. Then the
machine boots its disk even with the installer still plugged in, also after
the reboot that enrolls the keys. That needs
`boot.loader.efi.canTouchEfiVariables = true`; without it nix-pixie leaves the
firmware alone, and you take the installer out before the machine reboots.

With `first-boot`, the controller checks the installed system after that
reboot, with Secure Boot on: `nixosModules.default` has the SSH server wait for
the keys, so the boot that prepares them never answers (or order `sshd` after
`prepare-sb-auto-enroll.service` yourself). Without either, the controller
refuses a configuration with `autoReboot` before it erases anything, unless it
checks the first boot some other way (`bootCheck`).

To bring your own keys instead, for example the same ones for a whole fleet,
leave out `autoGenerateKeys` and have a hook write them below
`$PIXIE_OUT/files/<pkiBundle>/` before `secure-boot`: they are staged instead
of made.

### Hardware reports

With `facter.reportPath = "hosts/web1/facter.json"` on a machine, the target
runs [nixos-facter](https://github.com/nix-community/nixos-facter) after you
approved it and the report is written to that path before the build, ready for
`hardware.facter.reportPath = ./facter.json`.

### Servers that only boot their own image

Some providers only let you boot their own ISOs, a stock NixOS installer if
you are lucky. For these there is the agent as a package, to be run on the
server's console:

```sh
sudo nix --extra-experimental-features 'nix-command flakes' run github:oddlama/nix-pixie#agent
```

It shows a code like the installer does, and the controller finds it through
the relay. If you'd rather not involve one, append `-- --no-relay` to the
command above and give the controller `--target <ip>`. That needs UDP ports
47011 and 47012 to reach the server. The agent opens them in the NixOS
firewall by itself, a firewall of your provider is yours to open.

<details>
<summary>Until there is a binary cache</summary>

The command above would compile nix-pixie in the live system's RAM right now,
which you don't want. Build it on your machine and copy it over instead. Yes,
this needs the one ssh login that nix-pixie otherwise saves you, sorry. On the
stock installer that means running `passwd` on the console first.

```sh
agent=$(nix build --no-link --print-out-paths github:oddlama/nix-pixie#agent)
nix copy -s --to ssh-ng://root@<ip> "$agent"
ssh root@<ip> systemd-run --unit=pixie-agent "$agent/bin/nix-pixie-agent"
ssh root@<ip> cat /run/nix-pixie/code
```

</details>

### Devices without a screen

Boards that boot over USB or the network rather than from a USB stick, often
without a screen or keyboard, get the installer as netboot media: a kernel and
an initrd with the whole system inside, built from a NixOS configuration with
the device's platform and kernel.

```nix
installer = nixpkgs.lib.nixosSystem {
  modules = [
    nix-pixie.nixosModules.installer-netboot
    {
      nixpkgs.hostPlatform = "aarch64-linux";
      boot.kernelPackages = pkgs.linuxPackagesFor myBoardKernel;
      boot.extraModulePackages = [ /* out-of-tree drivers, e.g. the NIC's */ ];
      # Only these modules and what they need, for boot images with a limit
      nix-pixie.netboot.kernelModules = [ "nvme" "r8168" /* the board's */ ];
      # A USB gadget: a network interface (fe80::2) and a serial port
      nix-pixie.usbGadget.enable = true;
    }
  ];
};
# installer.config.system.build.nixPixieNetboot: kernel, initrd, cmdline
```

It needs nothing on the kernel command line, which some boot chains keep
short: it finds its system without `init=`, and its root is a RAM disk
whatever `root=` says. With the USB gadget, the host sees a network interface
and a serial port. The device's end of the link has the fixed address
`fe80::2`; the serial port shows the agent's status line by line
(`services.nix-pixie-agent.statusTty.json = true` for JSON lines), writes it
all again for an empty line, and takes commands such as `relay URL` and
`code CODE`.

The controller hands the device a code over that serial port, so nobody types
one:

```console
$ nix-pixie controller install --serial /dev/serial/by-id/usb-nix-pixie_... \
    --target 'fe80::2%usb0' --machine board --yes --wipe \
    --events /dev/fd/3 3>events.jsonl
```

`usb0` stands for the host's interface to the device. The controller waits for
the port and the interface to show up, and follows the interface when the host
enumerates the device anew. The code can also come from whatever boots the
device, as `systemd.set_credential=pixie.code:CODE` on its kernel command line
(and `--controller-code-file` here, with a code from `nix-pixie controller
new-code`), or be typed at the serial port. Once it approved the device, the
controller sets its clock, which on boards often starts months off.

Both sides prove the code to each other like a target's, without relays or any
discovery. For programs that drive the controller:

- **`--events FILE`** writes JSON lines as things happen: the steps, Nix's
  progress in bytes, notices, questions, the result and how it exits.
- **Exit codes** say how far it got: `3` no pairing, `4` failed before anything
  was erased, `5` failed after formatting began, `6` installed but the boot
  check failed, `130` interrupted.
- **`--offline`** keeps Nix from fetching anything, for stations without
  internet.
- **`firmware.uefi`** and **`firmware.setupMode`** tell the controller what the
  device boots with when its installer can't see the firmware.
- **`bootCheck = "hooks"`** leaves the check after the reboot to your hooks
  after `boot`, for devices that report on a serial port rather than over
  SSH. At least one hook must run after `boot`; together they have
  `--boot-timeout` seconds. A hook can hand over the host key it saw in
  `$PIXIE_OUT/seen-host-key`.

Closures travel compressed (zstd) through relays and over the internet, but
not over a cable or the LAN, where the target's CPU tends to be slower than the
link: `--compression zstd` or `none` decides otherwise. With `--bulk-via auto`
(or one of the target's addresses), they go over another network than the
session's: the session over the USB cable, the copy over the device's
Ethernet, back to the cable if that fails. That needs UDP 47013 to the target.

### Many devices, one configuration

A fleet of identical devices is one machine, installed many times, each time
with an id: `--id SN1234`, or a hook that writes it to `$PIXIE_OUT/id` (after
looking it up in an inventory, say).

```nix
machines.board = {
  hostKey = {
    mode = "pull";
    publicKeyPath = "devices/{id}/ssh_host_ed25519_key.pub";
  };
  # "The only NVMe", rather than a disks.json per device
  disks.rules.main.transport = [ "nvme" ];
  # One report for identical hardware; show where a device differs
  facter = { reportPath = "hardware/board.json"; mode = "compare"; };
  secrets.recipients = [ "age1..." ];
};
```

`{id}` makes `hostKey.publicKeyPath` and `facter.reportPath` per device, and
hooks get the id in `$PIXIE_CONTEXT`. The system itself is built once, as long
as nothing per device goes into the configuration: per-device keys and files
come from hooks instead. Several installs can run side by side, one controller
per device.

## 🔐 Security

The pairing code has two parts. The number is public and only says where to
meet. The three words are the secret: both sides use them as the password of a
[PAKE](https://en.wikipedia.org/wiki/Password-authenticated_key_agreement)
(SPAKE2) which is bound to the keys of their connection. Whoever doesn't know
the words can't complete it and gets exactly one guess per attempt, without
learning anything to try out offline. That is why three words are enough.

Protected:

- **Someone on your network** who listens or sits in the middle can't read or change anything, as everything is end-to-end encrypted and authenticated by the code
- **Guessing the code** gets three attempts before the target shows a new one, with pauses that grow up to a minute. That leaves about a one in 500,000 chance per day of trying.
- **A machine pretending to be your target** fails the pairing since it doesn't know the code, and the controller gives up after three of them
- **The relay** learns who talks to whom and how much, but none of the content. It can't pair with anything either.
- **Your own machine** opens no ports, and the target can't read your nix store, it only receives what you push
- **Disk approval** covers the evaluated devices and detected layout. Scripts need `--wipe` for recognised data. See [Disks](#disks) for limitations.
- **Disk keys** are sent separately from the store closure and written to tmpfs or ramfs on the target. They remain available to hooks until `finish` or session teardown, when the agent overwrites and removes them.
- **The first SSH connection** to the new machine is no leap of faith with a pulled or pushed host key, since it was fixed before the build and is checked after the boot

Not protected:

- **Whoever sees the code before you use it** can pair with the target in your place, or pose as the target towards you. Treat it like a password until it is used.
- **A tampered installer image** controls everything the target does and sees every secret you send it. Verify a downloaded image with `gh attestation verify`, or build it yourself.
- **A target that lies about itself.** The inventory is what the machine claims to be, and MAC addresses or serial numbers that pre-select a machine are hints, not proof. This is why you approve it.
- **A target behind NAT** can't be asked for its host key after the reboot. nix-pixie tells you which key to expect instead of waiting.
- **`hostKey.mode = "none"`** leaves nothing to compare the first boot against
- **Your hooks** run with your rights and get the secrets they ask for, like everything else in your flake

Have a look at [`docs/design.md`](docs/design.md) for the details, the
protocol and the reasoning behind all of this.

## 🔨 TODO

There is still a lot I am going to add.

- A proper TUI for the controller and one for the target's screen
- A binary cache
- PXE boot, so the target doesn't even need a USB stick
- kexec into the installer from any running Linux
- Resuming an install after the controller itself was stopped
- Installing a batch of machines from one controller process, with a single approval (today: one process per device, side by side)

## ❤️ Contributing

Contributions are whole-heartedly welcome! Please feel free to suggest new
features, report the hardware nix-pixie didn't get along with, or generally
help out if you'd like. [`docs/design.md`](docs/design.md) explains how things
work and why, and is the place to read before changing behavior.

```sh
# Enter the devshell with all dependencies (or use direnv)
nix develop
# Format all files
nix fmt
# Run the unit tests and clippy
cargo test --workspace
cargo clippy --workspace --all-targets
# Run a single NixOS VM test, or all checks (allow time for VM builds)
checks '^vm-relay$'
checks
```

`nix flake check` runs the same checks, but evaluates all VM tests in a single
process and needs a lot of memory for that. `checks` does them one by one.

## 🤖 LLM-ware

As you may have noticed, nix-pixie is LLM-ware. I designed it, but the
implementation was largely written by an LLM. It is tested by installing real
systems in VMs for every layout and scenario mentioned above, but at the end of
the day most of it is not written by a human.

## 📜 License

Licensed under the MIT license ([LICENSE](LICENSE) or <https://opensource.org/licenses/MIT>).
Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in this project by you, shall be licensed as above, without any additional terms or conditions.
