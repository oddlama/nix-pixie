# nix-pixie design

Status: draft. Captures decisions made so far plus concrete proposals for the
open parts. Items marked **VERIFY** are assumptions that need a VM test before
we build on them.

## Implementation status

| Area | State | Covered by |
|---|---|---|
| `pixie` metadata (lib + flake-parts module) | done (every configuration is a machine, `defaults` by name, match hints, pinned-disks file, host-key mode, facter path) | `checks.eval-metadata` |
| Pairing codes, wordlist, layout normalization | done | `nix-pixie-proto` unit tests |
| SPAKE2 pairing with channel binding | done | unit tests incl. relay attack and early-hangup guessing |
| Firewall-free discovery (DNS-SD + neighbour-table probes), controller never listens | done | `checks.vm-pairing` (controller behind the default NixOS firewall) |
| iroh over IPv6 link-local | done, via a fork of iroh (`oddlama/iroh`, branch `nix-pixie-link-local`) until upstream fixes iroh#4584 | `checks.vm-link-local`; regression test in the fork |
| NetworkManager on the operator's machine (direct cable) | done: the installer sends router advertisements on links nobody else serves, which keep NetworkManager's default profile up; without them its behaviour is pinned down | `checks.vm-link-local` (a whole install over the cable, throttled to span two of its 45 s rounds) |
| Agent service (target-shown code, rotation) | done | `checks.vm-pairing` |
| Controller `id` / `pair` / `serve` (scriptable, no full-screen TUI) | done | `checks.vm-pairing` |
| Controller console: live step list with Nix's progress, log lines above, questions below; plain lines without a terminal | done | unit tests of the rendering and of Nix's log; `checks.vm-install-hooks` (live, on a pty, Enter for the boot check), every other VM test (plain) |
| Installer ISO (`packages.installer-iso`) | builds, boots with UEFI, installs | `checks.vm-iso-uefi` (the image plus the test backdoor, link-local only); BIOS boot of the ISO only by hand |
| Release ISOs: x86_64 and aarch64, built by GitHub Actions for each published release, with checksums and build provenance attestations (`.github/workflows/release.yml`) | set up, not run yet | `actionlint` and `zizmor` in the treefmt check; the x86_64 ISO builds locally (1.5 GB, GitHub allows 2 GiB per file) |
| UEFI with systemd-boot (EFI system partition, boot entry in the firmware's variables) | done | `checks.vm-iso-uefi` |
| Preflight: boot loader vs the firmware the installer booted with | done | unit tests |
| Inventory, matching against the flake's `pixie` hints, approval/rejection, facter report into the repo (`git add`) | done (scriptable `controller pair`; TUI later) | `checks.vm-inventory` |
| Store push into the target's disk (`--push`, stock Nix worker protocol, never into RAM) | done | `checks.vm-push` (512 MiB under a 192 MiB memory cap; a whole system) |
| Disk selection (pinned, agnostic, fixed), disko, system pushed into the mounted root (`controller install`) | done | `checks.vm-disko`, `checks.eval-disks`, unit tests of the disk plan |
| By-pixie links on the installed system (udev rule from the GPT labels) | done | `checks.vm-disko` (rule on the target), `checks.eval-disks` |
| `nixos-install`, finalize (unmount, `zpool export`), reboot or power off, post-boot host key check | done | `checks.vm-install-*` (boots the installed disks in a second VM; a run where the key doesn't arrive fails with a mismatch) |
| Disk layouts, installed and booted: ext4, ZFS (pool exported, no forced import), btrfs subvolumes, LVM, mdadm RAID 1 on two disks, tmpfs root, LUKS, encrypted ZFS | done | `checks.vm-install-<layout>` |
| Encrypted layouts: LUKS (`passwordFile`, `settings.keyFile`), ZFS native encryption (created from `keylocation=file://`), passphrases typed in on the controller | done, interactive only | `checks.vm-install-{luks,zfs-encrypted}`, unit tests of what is needed and refused |
| Secrets from hooks: disk keys (`$PIXIE_OUT/disk-keys/<path>`, the terminal only for what's missing), host keys (push mode) | done | `checks.vm-install-luks-scripted` (no terminal at all), unit tests |
| Hooks: declared per machine or globally, ordered as a DAG with the install's steps, resolved and built before pairing, files into the installed system; `lib.hooks.agenixRekey` | done | `checks.vm-install-hooks`, unit tests of the ordering, file collection and placement |
| Host keys: pull mode (target generates, public key recorded in the repo before building) | done; no rekeying hook yet | `checks.vm-install` |
| Host keys: push mode (from a hook, stored on the target, checked after boot) | done | `checks.vm-install-luks-scripted` |
| Sessions outliving their connection (network gone for up to 10 minutes): reconnect, resume, every request carried out once | done | `checks.vm-push` (a push cut off for 35 s, and an interrupted controller that frees the target at once), `checks.vm-install-hooks` (a hook's program running through a 35 s cut); network namespaces by hand |
| Secure Boot with lanzaboote: keys made by lanzaboote's own units inside the installed system during the install and staged for systemd-boot, which enrolls them before Linux first starts (`secureBoot.prepareKeys = "install"`, a script the controller builds from the configuration); or by the first boot (`"first-boot"`). Setup Mode checked, and `pkiBundle` refused where the installed system's mounts hide it, before erasing | done | `checks.vm-iso-secure-boot` (from Setup Mode to Secure Boot on, with OVMF, one boot of Linux), `checks.vm-iso-secure-boot-first-boot`, `checks.secure-boot-keys` (the script on stand-ins for lanzaboote's units: conditions, cleanup, refusals), unit tests of the checks |
| The firmware boot entry lanzaboote doesn't make ("Linux Boot Manager", first in the boot order), when `canTouchEfiVariables` allows | done; that it wins over a USB stick ahead of it only on real firmware (OVMF puts QEMU's order first) | `checks.vm-iso-secure-boot` (entry made, listed), unit tests of efibootmgr's output |
| With keys left to the first boot, the SSH check sees the boot after the enrollment reboot: sshd waits for lanzaboote's key preparation (`nixosModules.default`, or ordered so by hand), configurations without that refused | done | `checks.vm-iso-secure-boot-first-boot` (sshd never started on the enrolling boot), unit tests of the refusal |
| Long sessions across link-local flaps | the installer avoids the flaps; a session that loses its connection to one anyway resumes | `checks.vm-link-local` |
| Targets on other networks (`--target HOST`, unicast probes) running the agent package on a stock NixOS live system (`nix run …#agent`) | done; this way the target must be reachable on UDP 47011/47012 | `checks.vm-remote` (target behind a router with its default firewall; plain NixOS, none of our modules) |
| Targets nobody can connect to (NAT, closed firewall): found at a relay with only the code, then a direct path where one can be punched. n0's public relays by default, `--relay URL` for others, `--no-relay` for none | done for target-shown codes | `checks.vm-relay` (no open ports; first a whole install through the relay with no route at all, then one over a punched path, with the host key checked after boot); by hand through n0's relay between two NATed network namespaces |
| Online guessing: rotation after 3 spent guesses, backing off 2 s doubling to 60 s | done | unit tests of the delay, `checks.vm-pairing` |
| A driving program's interface: JSON events (`--events`), exit codes by phase, the agent's status on a serial terminal (`console --plain`/`--json`), `--offline` | implemented, not yet VM-tested | unit tests of the console |
| Many devices, one configuration: `--id`/`$PIXIE_OUT/id`, `{id}` paths, `disks.rules`, `facter.mode`, side-by-side installs | implemented, not yet VM-tested | unit tests of the disk plan |
| Hooks: owners and directory modes (`files.json`), `target exec --stdin`, `context.json` to later hooks, `encrypted/` into the repo with age, `seen-host-key` and `bootCheck = "hooks"`, outputs in RAM only | implemented, not yet VM-tested | unit tests of the outputs |
| Store streams compressed with zstd by path (`--compression auto`): not to link-local or private addresses or any on the controller's networks, through relays and to other ones | done | `checks.vm-relay` (through the relay), `checks.vm-push` (`--compression zstd`, incompressible, under the memory cap), unit tests of the choice |
| Netboot installer (`nixosModules.installer-netboot`): nothing needed on the command line (no `init=`, any `root=` ignored), only chosen kernel modules | done in QEMU; not yet on a board | `checks.vm-netboot` (kernel and initrd alone, `console=ttyS0 root=/dev/vda` with that disk there) |
| USB gadget (`nix-pixie.usbGadget`: NCM with `fe80::2`, ACM for the status), added to a vendor's gadget if there is one | done on `dummy_hcd`; not yet on a board, nor into a vendor's gadget | `checks.vm-netboot` (the host's side in the same machine) |
| A controller's code at the console, as `nix-pixie code`, or from a credential; `--serial` to hand it over, the port the controller's alone (`TIOCEXCL`, waiting while another process has it) | done; the credential only by unit tests | `checks.vm-netboot` (a controller started before the device is plugged in), unit tests |
| Status terminals: replay on an empty line, echoes ignored (also spelled out, `^[`), reopened after a hang-up | done | `checks.vm-netboot`, unit tests |
| The target's clock set from the controller's | done | `checks.vm-pairing` (3 days behind, the real-time clock too); by hand, a whole install through a relay after a 10 min step |
| Link-local `--target` and reconnects following an interface's new index | the first done, reconnects implemented | `checks.vm-netboot` (an interface that shows up late, under a new index), unit tests |
| The target's addresses by NIC: in the pairing summary, and again before it leaves (`targetAddresses`) | done | `checks.vm-inventory` |
| The check after the install also at the EUI-64 link-local addresses of the target's MACs, on the links shared with it; all addresses asked at once | done | unit tests |
| Disk keys kept in RAM for the hooks after `install` (`diskKeys`), overwritten and removed at `finish` | done | `checks.vm-install-luks-scripted` (a hook adds a passphrase with the kept key), unit tests of the wipe |
| Store copies over another network than the session's (`--bulk-via auto\|ADDR`): a bulk endpoint bound to that address alone, falling back to the session | done in VMs; not yet over a board's USB and Ethernet | `checks.vm-bulk` (to the other network, auto, a wrong address, the network cut midway) |
| Host keys and hooks' files refused where the installed system's mounts would hide them (bind mounts from `fileSystems`, `systemd.mounts`, a systemd initrd's mounts below `/sysroot`) or lose them (a tmpfs), with the path to use instead | done; impermanence's single `files` (links or mounts from services) aren't seen | unit tests of the placement; the mounts evaluated from a configuration with impermanence's mounts by hand |

## Goal

Take a machine with nothing on it to a fully installed NixOS system defined in
the user's flake. The machine only boots our installer image; at most someone
enters or reads one short code. Everything else happens on the controller.

nix-pixie is a **library with hooks**, not a framework. It works with any
existing `nixosConfigurations`. Common features (facter, agenix-rekey, sops,
host keys) are opt-in. We take good ideas from clan-core without its inventory
or opinions.

## Decisions (agreed)

| Topic | Decision |
|---|---|
| Language / UI | Rust, single binary, ratatui TUI for the controller |
| Nix tooling | flake-parts, treefmt-nix, nix-cargo-integration, numtide devshell |
| Consumers | `flakeModules.default` **and** a plain `lib` usable without flake-parts; generic installer image + controller runnable from our flake |
| Primary boot path | Our installer image (extends the NixOS installer; same kernel/fs support) with the agent autostarted. PXE only serves that image, for convenience. kexec is nice to have |
| Closure transfer | **Push** from controller straight into the target's on-disk store after disko. Never staged in tmpfs. Target can never read the controller's store |
| diskoScript | Built on the controller, pushed as a store path |
| Approval | Controller always approves. Warn on existing partitions/data |
| Upstream cache | Off by default (direct push assumed faster); can be enabled per session in the controller |
| Host keys | Both push (controller provides key) and pull (target generates, controller rekeys) |
| Disk selection | Two modes: pinned (real id written to repo) and agnostic (stable alias path) |
| Facter | Supported (opt-in) |
| Building | Controller only coordinates; building uses whatever the host has (binfmt, remote builders, trebuchet…). Clear errors on arch mismatch |
| Physical steps | Controller enters wait mode and notifies until the user finishes the step |
| Network | mDNS/DNS-SD + probes + iroh, and a relay for targets on other networks; optional DHCP server for direct-cable setups; fully airgapped must work |
| Operator's firewall | Needs no open ports. The controller only dials out (see §1) |
| License | MIT |
| Scope v1 | LAN and airgapped; targets the controller can reach by address (`--target`, e.g. a server on the internet); and targets it can't reach at all, through a relay both connect to (§1) |
| Relays | n0's public iroh relays unless told otherwise; any `iroh-relay` can be used instead, or none |
| Default pairing | Mode 3 (target shows code, operator types it on the controller). Mode 2 (controller shows code) also available |
| Auto-approve | Match hints only pre-select a configuration. `--yes` explicitly authorizes unattended approval; erasing recognised data additionally requires `--wipe`. |
| Name | nix-pixie (binary `nix-pixie`) |

## Components

```
nix-pixie (one binary)
├── controller   TUI, session state machine, eval/build via `nix` CLI, hook runner, store push
├── agent        runs as root in the installer: discovery, pairing, inventory, disko, receive store, install
└── netboot      optional privileged helper: DHCP / proxyDHCP / TFTP / HTTP (dnsmasq subprocess)
```

The controller runs as the **normal user**. Only `netboot` needs root
(ports 67/69, interface config) and runs as a separate process. We don't want
flake evaluation, hooks and secret decryption running as root.

## 1. Discovery and transport

- **Data plane: iroh (QUIC, endpoint = ed25519 public key).** Each connection
  is end-to-end authenticated against the pinned endpoint id. ALPNs:
  - `nix-pixie/ctrl/3`: control messages (length-prefixed postcard), including output and progress
  - `nix-pixie/resume/3`: a new connection continuing an approved session
  - `nix-pixie/store/3`: separate bulk endpoint (regular store streams share the session)
  - `nix-pixie/rendezvous/1`: discovery, with a versioned announcement

  Version 3 is incompatible with earlier disk inventories and `ExecExited`
  replies. The agent and controller must agree before pairing. Representative
  frame bytes and ALPNs are pinned in `nix-pixie-proto/tests/protocol.rs`.
- **The controller never listens.** Only targets announce themselves, and the
  controller always dials. Pairing roles are about who *owns the code*, not
  who opened the connection (§2). So the operator's machine needs no open
  ports, which matters because we can't change its firewall.
- **Discovery on the local network, two ways, merged**
  (`crates/nix-pixie/src/{discovery,mdns,probe}.rs`). Both carry the same
  `Announcement` (endpoint id, iroh port, pairing state, label;
  `nix-pixie-proto/src/announce.rs`), and so does the third way, for other
  networks ([Relays](#relays-targets-nobody-can-connect-to)):
  - **DNS-SD** `_nix-pixie._udp.local` via `mdns-sd`. On the controller this
    only works if its firewall lets mDNS replies in. A stateful firewall drops
    them: replies to a multicast query come from the responder's unicast
    address and match no connection-tracking entry. The default NixOS
    firewall does exactly that.
  - **Probes** on UDP 47012. The controller sends one probe to the broadcast
    address and to `ff02::1`. Targets answer, and to do so their kernel first
    sends an ARP request or neighbour solicitation, which puts them into the
    controller's neighbour table, even though the controller's firewall drops
    the reply itself. The controller then probes every neighbour by *unicast*
    (read via `ip -json neigh`). Replies to those match the outgoing flow and
    pass any stateful firewall. That's a handful of packets, not a subnet
    sweep, and it needs no privileges.
  - **Cached-neighbour catch:** if the target still has the controller cached,
    it sends no ARP/NS, and the controller learns nothing until the entry goes
    stale (5–10 s). So the agent (root) flushes its neighbour entry for a
    prober before replying, at most once per prober every 10 s. Measured:
    pairing right after a NetworkManager flap went from 8.5 s to 0.4 s.
  - Probes are padded to 512 bytes, so replies are always smaller and a forged
    source can't use targets as amplifiers. Replies echo a random nonce. Targets
    reply at most 50 times a second.
  - The IPv4 probe goes to the subnet's *directed* broadcast, computed from
    address and netmask. Not the broadcast address getifaddrs reports: for
    addresses configured without one (`ip addr add 192.168.1.1/24`, NixOS
    scripted networking), that is the interface's own address.
  - When nothing is found, the error lists the interfaces and what each method
    saw. With `--discovery mdns` and zero records, it says the firewall
    probably drops mDNS replies. A target that was found but not reachable gets
    its own error, with the addresses tried.
- **Dialing** (`crates/nix-pixie/src/controller.rs`, `Dialer`):
  - After the first sighting, wait 600 ms to collect all of the target's
    addresses (they arrive via different probes and DNS-SD). Then dial
    everything except IPv6 link-local, unless link-local is all there is.
    Link-local depends on scope ids, and NetworkManager removes it whenever it
    gives up on DHCP.
  - A pairing attempt that broke before any guess was spent (lost connection,
    timeout) is retried when new addresses show up. Wrong codes, wrong roles
    and wrong versions are final.
- **Airgapped:** nothing here needs anything outside the LAN. The relays
  (next section) are tried and, when out of reach, ignored: `checks.vm-pairing`
  and every install test run that way, since test VMs have no internet. With
  `--no-relay` on both sides iroh contacts nothing but the peer. n0's address
  lookup (which would publish endpoints in DNS) is never used
  (`presets::Minimal`).
- **Names of relays are looked up by the system's resolver** (`getaddrinfo`,
  so `/etc/nsswitch.conf` counts), not by iroh's own (`dns.rs`). iroh's asks
  Cloudflare, Google and Quad9 when the system's name servers don't answer,
  and opens a socket per datagram: where no name server answers at all, an
  agent with the default relays held about 600 sockets at a time (870 seen),
  every half minute. With the usual limit of 1024 open files, pairings and
  approvals that fell into such a burst failed with "Too many open files".
  Now each name is looked up by one thread at a time, however often iroh
  asks, and the same agent stays at about 20 open files
  (`checks.vm-pairing`). Addresses that were found are handed out again for
  30 s, because the system's resolver may need longer to succeed than the 3 s
  iroh waits before it asks again.
- **Direct cable (laptop ↔ switch ↔ server) needs no DHCP for pairing.** The
  installer brings up IPv4 and IPv6 link-local on all wired links (networkd
  `LinkLocalAddressing=yes`). Findings, all in `checks.vm-link-local`:
  - **iroh 1.4.1 can't do link-local**: it drops IPv6 scope ids (upstream
    iroh#4584, open). The fix proposed in that issue works: one helper that
    unmaps IPv4-mapped addresses but keeps the scope id, used at six call sites
    in `socket/transports.rs`, `socket/transports/ip.rs` and
    `socket/remote_map/remote_state.rs`. With it the VM test passes; without it,
    the connection times out. We pull it in via `[patch.crates-io]` from
    `github.com/oddlama/iroh`, branch `nix-pixie-link-local` (on tag `v1.4.1`):
    the fix, a regression test that fails without it, and a commit that
    copies the workspace `[lints]` into the crates, because dream2nix can't
    vendor git crates that inherit them. The branch name has no `/`: dream2nix
    copies the URL-encoded branch from `Cargo.lock` into cargo's source
    replacement, which then doesn't match. The analysis is posted on
    iroh#4584. Once it has `ready-for-pr`, propose the first two commits
    upstream (`git push origin nix-pixie-link-local~1:refs/heads/link-local-scope-id`
    in the fork); the lints commit is only for us. Drop the fork once upstream
    releases a fix. Our discovery knows the scope id (probe replies and mDNS records
    carry the interface they arrived on), so iroh needs nothing else.
  - **NetworkManager's default wired profile** fails the activation every 45 s
    when no DHCP lease arrives, and each time *deletes the link-local address*,
    flushes the neighbour table, and re-adds the address as tentative (usable
    ~2 s later). Pairing survives it, a connection may not: in
    `checks.vm-link-local` the agent dropped its last path 19 s after a flap
    (`LastOpenPath`) and the connection timed out, although the address was
    back after 2 s. Sessions now resume after that (see
    [Losing the connection](#notes-on-the-flow)), so a flap costs about 30 s
    rather than the install. Why iroh's path doesn't recover is still open.
    At the flap the controller logged `sendmsg failed with Invalid argument`
    and `halting segmentation offload`: noq sends without GSO from then on,
    which is slower but not the cause. The same EINVAL in network
    namespaces (the address deleted and re-added 70 ms later, as
    NetworkManager does) left the push going.
  - **A failed UDP rebind is different from a lost path.** In one
    `checks.vm-inventory` run, shortly after a DHCP lease arrived and just
    as facter started, both of the agent's IP transports failed to rebind
    (`AddrInUse`). `netwatch` logged `socket closed`, and the session timed
    out. Rerunning the VM passed. The trigger isn't established. In netwatch
    0.19.3, `SocketState::rebind` closes the old socket before binding and
    leaves it closed on error. `UdpSocket::rebind` propagates that error
    before waking the waiters and doesn't set the broken flag that triggers
    `maybe_rebind`. With no relays the QUIC driver can even exit entirely.
    While waiting for a pairing or resume, the agent checks the original
    bindings every five seconds. Only an exclusive bind succeeding on the
    exact socket address triggers a replacement IP listener, using the same
    endpoint identity without a second relay registration. The listeners
    share one pairing budget, resume queue and request history. The controller
    can instead redial from a new ephemeral port with its original identity
    and relay settings. `checks.vm-rebind` forces `EADDRINUSE` on both ends
    during a facter request and checks that facter runs once, the reply is
    delivered and the next pairing works.
  - **Router advertisements keep the profile up.** One RA completes the
    profile's IPv6 setup (`ipv4.may-fail` is on by default), and the device
    stays activated without DHCP. So the installer (`nixosModules.installer`)
    watches its wired links, and on one that has carried a signal for 10 s
    without a DHCP lease or a router there (no RA-learned routes), runs radvd:
    router lifetime 0 and no prefixes, so nobody routes through it or gets an
    address from it. Never on links that somebody else serves: NetworkManager
    takes the DHCPv6 flags from the latest RA, so one more could change what
    a LAN's hosts do, and rogue-RA monitors would notice. Unplugging stops
    it, so the next network is looked at anew. radvd rather than networkd's
    own RA sender, which would need a reload that reconfigures the link while
    someone may be pairing.
  - For targets that aren't our installer (the agent package on another live
    system), the profile we recommend, which the test shows is stable:
    `nmcli connection modify <profile> ipv4.method disabled ipv6.method link-local`.
  - **The NixOS installer profile enables NetworkManager too.** In our image,
    NetworkManager leaves Ethernet alone (`unmanaged = type:ethernet`) and keeps
    Wi-Fi (`nmtui`), and networkd owns wired links. Otherwise the installer
    would flap the same way.
- **Optional DHCP** (`nix-pixie netboot --dhcp IFACE`): dnsmasq with a per-session
  config. Before serving, send a DHCPDISCOVER probe and **refuse to serve if
  another DHCP server answers**, unless `--force`. A rogue DHCP server on an
  office LAN causes an outage. proxyDHCP mode for PXE on networks that have
  DHCP already.
- **Targets on other networks** (`controller pair|install|serve --target
  HOST`, repeatable): instead of DNS-SD and broadcasts, the controller probes
  only the given addresses by unicast, every 1.5 s. HOST is an IP address or
  a name, looked up before anything else so a typo fails early. The reply is
  the same announcement as on a LAN, so pairing, approval and the install run
  unchanged; the code still authenticates the target, and the controller
  still only dials out. The target must be reachable on UDP 47011 and 47012:
  a server with a public address, or one behind a VPN or port forwarding.
  The probe reply is shorter than the (padded) probe, so an agent on the
  internet is no amplifier. `--target` turns the relays off: the address is
  all it needs.

### Relays: targets nobody can connect to

A target behind NAT, or behind a firewall nobody opened, can't be probed.
What both sides can do is connect *out*, to a relay: an iroh relay forwards
packets between the endpoints connected to it (over HTTPS), addressed by
endpoint id, without being able to read them. So the controller could dial
the target through a relay, if it knew the target's endpoint id. All it has
is the code. (`crates/nix-pixie/src/rendezvous.rs`,
`nix-pixie-proto/src/rendezvous.rs`)

- **The rendezvous.** While a target shows a code, it runs a second iroh
  endpoint whose *secret* key is `SHA-256("nix-pixie rendezvous 1\0" ||
  nameplate)`. The controller derives the same key from the nameplate the
  operator typed, so it knows that endpoint's id, dials it through the
  relays, and reads one short stream: the target's announcement, the same
  one DNS-SD and probes carry. From there on nothing is new: `Discovery`
  merges it as a third source, the controller dials the announced endpoint
  (through the relays, and at any addresses the LAN methods found), and
  SPAKE2 decides whether it is the right machine.
- **Nothing but a relay is needed.** No mailbox server, no DNS or pkarr
  records, no DHT. So one self-hosted `iroh-relay` replaces n0's entirely.
- **Unauthenticated on purpose.** The rendezvous key is derived from the
  public half of the code, so anyone can sit at a rendezvous and answer.
  That is a forged announcement, as on a LAN: the controller dials the
  wrong machine, pairing fails, and after 3 such machines it stops and says
  that someone may be impersonating targets. The secret words take no part,
  so neither the relay nor an impostor learns anything that helps guessing
  them.
- **Six-digit nameplates.** On a LAN a target sees which nameplates are
  taken; at a relay nobody can list them, so a random one has to be unlikely
  to collide: 100000 to 999999. A relay hands an endpoint id to whoever
  connected under it last, so two targets with the same nameplate would
  displace each other (the controller keeps asking and tries everyone who
  answers). A target without relays keeps the short ones (1–99), and the
  number of digits tells the controller where to look: for a short
  nameplate it contacts no relay at all.
- **Which relays.** n0's public ones unless told otherwise. `--relay URL`
  (repeatable) on `agent` and on `controller pair|install`, or
  `services.nix-pixie-agent.relay.urls`, names others; `--no-relay` or
  `relay.enable = false` uses none. Both sides need the same setting,
  because the controller asks at every relay of *its* setting. A target
  with other relays than the default prints them with its code:
  `nix-pixie controller pair --code … --relay https://…`.
- **What a relay learns:** who talks to whom (endpoint ids, IP addresses,
  volume, timing), and that it is nix-pixie (the protocol name is in the
  QUIC handshake, which is only protected against observers who don't see
  its first packet). Not the code's words, the inventory, keys or the
  system: all of that is inside the end-to-end encrypted connection. It can
  also see which nameplates are waiting, and so can anyone willing to try
  all 900,000; what they get is a machine to guess codes at, three per code
  with growing pauses (§2).
- **No relay in reach** (airgapped, or a captive network): the code shows
  right away, and after 15 s the target's screen says that only controllers
  on its network will find it; it keeps trying. Its screen tells every
  change (`relay_status.rs`): reachable, not reachable with the last error,
  lost and back, and each code shown says how things stand. 15 s without the
  relay count as unreachable, so a network that is still coming up or a
  relay that restarts doesn't alarm anybody. The controller's error lists the relays
  next to DNS-SD and probes: `relay: this machine reached none of n0's
  public relays`, or `no target waiting at …`.
- **Direct paths.** Through the relay the two exchange their addresses and
  send to each other at the same time, which opens NAT mappings and stateful
  firewalls for the answers; the connection then moves to that path. The
  approval shows which it is (`Paired with web1 (relayed through
  https://…)`, or the address), the JSON result has `route` (`direct` or
  `relay`), and before the system is sent the controller warns if it would
  still go through the relay. n0's relays throttle (seen from behind NAT:
  "the relay is rate-limiting this endpoint"), so an install through one is
  slow. With an own relay that is your bandwidth to spend.
- **After the install** the controller looks for the installed system's
  SSH server where it found the installer (§3). A target found only at a
  relay has no such address. The one a direct path leads to may be a NAT's,
  and whatever answers SSH there is another machine: a false "host key
  mismatch" at best. So the controller asks the target for its interfaces'
  addresses (`RequestAddresses`) and checks the host key at the path's
  address only if the target has it itself, as a server with a public
  address does. Otherwise it doesn't wait, says why, and prints the key to
  expect (`hostKey.skipped` and `hostKey.expected` in the result); hooks
  after `boot` don't run then.
- **Controller codes** (mode 2) have no nameplate, so `controller serve` and
  `agent --controller-code` use no relay ([Future ideas](#future-ideas)).

### Why not magic-wormhole itself

The relay rendezvous is the wormhole idea (a public nameplate to meet at,
secret words for the PAKE) on infrastructure we need anyway. The protocol
itself didn't fit:

- It needs its mailbox server, which by default is on the internet. That
  breaks airgapped installs; on a LAN, DNS-SD and probes need no server.
- Wormhole codes are single-use per pair. The controller code is reused by
  many targets.
- We would still need iroh for data and a channel binding between the two
  protocols.

What we take from it: SPAKE2, a numeric nameplate plus words, tab-completion
against the wordlist, and rotating the code on failures.

## 2. Pairing and trust (concrete proposal)

### Identities

- **Controller:** a long-term iroh key in `$XDG_STATE_HOME/nix-pixie/identity`.
  The public key can go into the flake (needed for baked images).
- **Target agent:** a fresh key generated each boot, in RAM only.

### Pairing modes

All modes end in the same state: both sides have pinned each other's endpoint
id, then the operator approves on the controller.

1. **Baked image (zero-touch, strongest).** The image or the PXE kernel command
   line (`pixie.controller=<endpoint-id>[@addr]`) contains the controller key.
   The target dials it and authenticates the controller via iroh. Possession of
   the image counts as enrollment, so the operator still approves based on the
   hardware fingerprint. PXE-served images get this automatically, because the
   controller writes the kernel command line.
2. **Controller code (your original flow).** The controller shows
   `river-candle-moss`. The operator types it on the target, which then
   announces "I typed a controller code". The controller finds such targets
   and dials them, and runs SPAKE2 as the code owner.
3. **Target code (default when the target has a screen).** The target
   shows `482913-river-candle-moss`. `482913` is a public nameplate, in the
   target's announcement and the name of its rendezvous at the relay; the
   words are secret. The operator types it into the controller TUI.
   Benefits:
   - The target needs no keyboard.
   - The code is single-use and tied to exactly one machine.
   - The operator types on their own keyboard layout (see below).
4. **Headless with no screen:** only baked or PXE mode. With a plain generic
   image and no screen, nothing can authenticate the machine. That would be
   trust on first use plus approval, which we should offer only behind an
   explicit flag and a warning.

### PAKE details

Implemented in `crates/nix-pixie-proto/src/pair.rs`.

- `spake2` crate, symmetric mode, with identity `nix-pixie/pair/1`. The
  password is the canonical spelling of the whole code.
- **Channel binding is mandatory.** The PAKE runs *inside* an iroh connection
  whose encryption keys don't come from the PAKE. Without binding, an attacker
  holding two iroh connections can relay the SPAKE2 messages: both ends
  "succeed" while each one is actually talking to the attacker. Fix: the key
  confirmation is `HMAC(confirm_key(K), sender_role || version ||
  ctrl_endpoint_id || target_endpoint_id || both SPAKE2 messages)`, with the
  endpoint ids as iroh authenticated them on each side. The sender's role
  stops reflection. A unit test relays a full exchange and requires both
  sides to fail; with the ids removed from the MAC, that test fails.
- **The typist confirms first.** The side that owns the code sends its MAC
  only after verifying the typist's. Otherwise an attacker could send a guess,
  receive the owner's MAC, check the guess, and hang up. That would look like a
  dropped connection, not a wrong code. With this order, every real guess ends
  in a `Mismatch` on the owner, which is exactly what it counts. Who dials is
  independent of this: the controller always dials.
- **Both sides have a guess budget.** The mirror image of the above: a rogue
  *owner* sees the typist's MAC first and can check one guess, then hang up.
  So `pair` reports `guess_spent`. The owner sets it on a wrong confirmation.
  The typist sets it as soon as its MAC is out, whatever happens next (tracked
  across the timeout, which `pair` applies itself). After 3 spent guesses, the
  owner rotates its code, and the typist gives up and asks for the code again.
  Unit tests cover each case, including that an early hangup or a stalled peer
  doesn't count.
- **Wordlist:** EFF Short Wordlist #1 (CC BY 3.0 US) minus `yo-yo`. That's
  1295 words of 3–5 letters, so 3 words ≈ 31 bits. The PAKE makes this
  online-only: one guess per attempt. The code owner rotates after 3 wrong
  guesses and logs an alert ("someone may be guessing"). Rotating rather than
  locking out avoids a permanent DoS. Timeouts and protocol errors don't count,
  since they reveal nothing.
- **Backing off between codes.** On a LAN, guessing needs a machine on that
  network. An agent on the internet (`--target`) or at a relay can be
  dialled by anyone, and
  rotation alone only bounds guesses by how fast pairing round trips go. So
  the owner waits before showing the next code: 2 s, doubling up to 60 s.
  That leaves 3 guesses a minute, about 1 in 500,000 per day of the agent
  running. An operator who mistyped three times waits 2 s.
- **Nameplates** are 1–99 for a target without relays, which surveys DNS-SD
  for 2 s and picks an unused one, and six digits for a target that also
  waits at a relay (§1). Collisions are still possible, so the controller
  tries every target with that nameplate.
- **No emoji SAS.** The Linux VT (fbcon) can't render emoji. With PAKE plus
  approval a SAS adds nothing, and mode 3 already covers screen-without-
  keyboard machines.
- **Keyboard layouts.** The installer console defaults to US. On QWERTZ, y and
  z are swapped; AZERTY also swaps a/q and w/z. Mitigations:
  - Tab-completion against the wordlist. **Implemented on the controller**
    (`ui/code.rs`): without `--code`, it asks right before pairing, completes
    words with Tab, marks tokens no word starts with, and refuses an
    invalid code on Enter without losing the line. Completion only consults
    the public list, so it reveals nothing, and nothing typed is kept (no
    history). Typed in, the code also stays out of the shell's history and
    `/proc/*/cmdline`, which `--code` doesn't.
  - Normalizing layout confusions before the PAKE (map the input through
    QWERTZ/AZERTY inverses and keep the variant made of valid words).
    **Implemented:** a unit test checks that every word, typed on US, QWERTZ
    or AZERTY, normalizes back to itself. The EFF list needed no removals for
    this. Separators can be any non-alphanumeric character (except `;`, which
    is AZERTY `m`), because `-` moves between layouts.
  - A layout switch key on the target UI.

  This is another reason to prefer mode 3.

### Trust consequences

- The controller sends secrets to the target only after pairing **and**
  approval.
- MAC, DMI serial and similar matches are **hints** that pre-select a
  configuration. They never authenticate. A script passing `--yes` explicitly
  approves the paired target, including when a single match selects the machine.
- **All data from the target is untrusted:** facter JSON, disk list, logs,
  host pubkey.
  - Enforce size limits.
  - Validate disk ids (`^[A-Za-z0-9._:+-]+$` under `/dev/disk/by-id`), since
    they end up in generated disko shell scripts and in the repo.
  - Strip control characters from anything rendered in the TUI.

## 3. Session flow

```
target boots ─► network (DHCP | IPv4LL | IPv6LL) ─► DNS-SD ─► pair ─► APPROVE
  ─► inventory ─► select config + disks + options
  ─► [pull] keygen in tmpfs ─► hooks (rekey, write repo files) ─► build ONCE
  ─► preflight ─► CONFIRM (destructive) ─► push diskoScript closure (tmpfs, small)
  ─► disko ─► start /mnt store receiver ─► PUSH toplevel into /mnt
  ─► extra files ─► nixos-install --system ─► [wait-mode hooks] ─► finalize ─► reboot
  ─► post-boot verification
```

### Notes on the flow

- **Inventory** (implemented: `nix-pixie-proto/src/inventory.rs`, collected by
  `crates/nix-pixie/src/inventory.rs`), sent right after pairing:
  - system double, CPU, RAM, hostname
  - firmware: UEFI/BIOS, Secure Boot, setup mode (efivars)
  - DMI vendor/product/serial/uuid. Known placeholder values ("To Be Filled
    By O.E.M.", ...) are dropped, so they can't make unrelated boards match
    the same `dmiSerial` hint.
  - physical NICs with MACs and link state
  - disks from `lsblk --json`: size, model, serial, transport, `/dev/disk/by-id`
    names (only ones passing `is_valid_disk_id`, since they end up in disko
    configs), partition table, filesystem signatures on the disk and
    everything stacked on it (partitions, LUKS, LVM), and whether anything on
    it is mounted or used as swap (`in_use`, never installable: the boot
    medium, for one)
  - the facter report only on request, after approval, and only for machines
    with `facter.reportPath`
- **Matching:** the controller evaluates `<flake>#pixie` *before* pairing, so a
  broken flake or an unknown `--machine` doesn't use up the code. MAC and DMI
  serial hints suggest a machine; a single match is pre-selected, several are
  reported as ambiguous. `--machine` overrides, and the summary says when it
  contradicts the hints.
- **Approval:** the operator sees a summary (sanitised again on the controller)
  and answers y/N (`--yes` in scripts). `Reject` sends the target back to a
  fresh code. Approval may take as long as the operator needs; iroh's
  keep-alives hold the session (tested with 40 s).
- **Delivery of the last message:** the controller finishes its send stream
  and waits for the peer's acknowledgement before closing. Closing right after
  a write discards data still in flight, which lost the `Reject` in the first
  version.
- **Reinstall detection (opt-in).** Mount existing filesystems read-only
  (ext4 `ro,noload`, xfs `ro,norecovery`, zpool `import -o readonly=on -N`)
  and read `/etc/hostname` and `/etc/ssh/ssh_host_ed25519_key.pub`.
  - If the pubkey matches a machine known in the repo, pre-select that machine.
  - In pull mode, offer to **reuse the old host key**, which avoids rekeying.
- **Generate keys before disko, not after.** In pull mode the target
  generates the host key in tmpfs (a few bytes) right after approval. The
  controller then rekeys and builds **once**. The disk is wiped only after
  everything is built, and there's no second build/push round. The agent
  copies the key into `/mnt` after disko.
  - Implemented (`hostKey.mode = "pull"`): `ssh-keygen -t ed25519` on the
    target, the public key checked strictly on the controller and written
    to `hostKey.publicKeyPath` (`git add`) before the configuration is
    evaluated. The key goes to the first ed25519 path in the configuration's
    `services.openssh.hostKeys` (so impermanence setups work), 0600, right
    before `nixos-install`; refused before erasing if the installed system
    would bind-mount another directory over it or keep it in memory.
    Rekeying hooks come with the hooks interface.
- **Preflight (fail before wiping):**
  - `hostPlatform.system` of the config == target arch (implemented)
  - no other disk carries partition labels or pool names the layout creates
    (implemented, see Disks)
  - bootloader vs firmware (systemd-boot/lanzaboote config on a BIOS machine
    can't boot). Implemented: systemd-boot, lanzaboote, EFI-only GRUB and
    `canTouchEfiVariables` are refused when the installer booted with BIOS;
    BIOS-only GRUB is refused when it booted with UEFI (it would need CSM).
  - Secure Boot keys that can't be enrolled: a configuration whose first
    boot enrolls them (lanzaboote's `autoEnrollKeys`) is refused unless the
    firmware is in Setup Mode (implemented). Otherwise the enrollment fails
    on that boot, and the machine runs without Secure Boot without anybody
    noticing. Keys staged during the install: `pkiBundle` on a filesystem
    the installed system keeps there (implemented, see the Secure Boot plan).
  - number of disks the disko config needs vs selected
  - fixed partition sizes vs disk size
  - closure size (`nix path-info -S`) vs the expected `/mnt` capacity
  - airgapped: `nix build --dry-run --offline` shows nothing to fetch
- **Destructive confirm:** warn if partition tables, fs signatures or a
  detected NixOS install are present (see [Order of operations](#order-of-operations)).
- **Clock.** Airgapped hardware often has a wrong RTC (dead CMOS battery). Over
  the authenticated control channel the controller sends its time and the
  agent sets the clock. Otherwise TLS certificates (nix-grpc mTLS) fail with
  "not yet valid", and the installed filesystems get wrong timestamps. iroh
  uses raw public keys, so it isn't affected.
- **Finalize:** run `zpool export` for every pool disko created (otherwise the
  first boot needs a force import), unmount, then reboot, power off or kexec.
  - Implemented: `--then reboot` (default), `poweroff` (e.g. to remove the
    installer medium) or `stay` (everything stays mounted for inspection).
    The agent syncs, unmounts the root recursively, exports the
    configuration's `disko.devices.zpool`s, and shuts down once the
    controller has disconnected (at most 30 s later). kexec isn't done.
- **Post-boot verification:** wait for the host and compare `ssh-keyscan`
  against the expected host key (known in both push and pull mode). Optional
  `post-reboot` hooks.
  - Implemented: after closing the session, the controller asks the addresses
    where the installer was reached, including link-local addresses re-scoped
    by interface name. With an expected key it also asks newly reported IPv4
    leases on an already shared link. This check needs an ed25519 key
    (`--boot-timeout`, default
    600 s), on the configuration's first `services.openssh.ports` entry. It
    asks at a fixed pace (`--boot-check-interval`, default 30 s), once more
    at the deadline, and right away when the operator presses Enter, after
    which the pace counts anew. No retry loop and no backoff: a machine that
    stays powered off until somebody pulls the USB stick isn't asked
    hundreds of times meanwhile, and there is no backoff to wait out once
    it is up. Every check is logged; the step counts down to the next.
    `Finished` carries the installer's own host key, which is ignored, since
    it may still answer while the target goes down. Any other key than the
    expected one fails at once with HOST KEY MISMATCH. In mode `none` the
    new key is reported, unverified. Skipped if the configuration doesn't
    enable sshd. The result is `hostKey` in the JSON; exit status 6 if the
    check fails. For targets found only at a relay, see
    [Relays](#relays-targets-nobody-can-connect-to).
- **Losing the connection** (implemented: `crates/nix-pixie/src/link.rs` on
  the controller, `session` in `agent.rs`, the handshake in
  `nix-pixie-proto/src/ctrl.rs`). A connection that hears nothing for 30 s
  (QUIC's idle timeout; iroh sends keep-alives every 5 s) is lost on both
  sides. After approval that doesn't end the session:
  - Every request but `Approve` and `Reject` gets exactly one final reply,
    one at a time, and both sides count the replies. The target keeps its
    last one.
  - The controller dials the target again (where it was announced, and
    where it was last reached) with ALPN `nix-pixie/resume/3` and sends
    `Resume { answered }`. The target answers `Resumed { answered }` with
    its own count, followed by its last reply if it is one ahead. With equal
    counts the request never arrived, and the controller sends it again. So
    no request runs twice (disko never formats twice) and none is lost. Any
    other difference ends the session.
  - Only the paired controller's endpoint id gets in, which iroh's handshake
    proves, as for store streams. Everybody else is turned away (`busy`).
  - The controller reconnects as soon as it notices: a request that fails
    does it, and a background task does it while no request waits, so a
    controller busy building for an hour doesn't leave the target waiting
    for its next request. It tries for 10 minutes, pausing 1 s, doubling up
    to 10 s.
  - The target finishes what it runs (disko, `nixos-install`, a hook's
    program). Output meanwhile is dropped; the reply is kept. `ExecExited`
    counts all stdout and stderr bytes, including those a connection lost.
    `Link` compares these with the received bytes, counts the reply and fails
    the request on a mismatch. A program is not rerun to recover output.
    Bounded requests allow an additional 45 seconds for QUIC to notice a
    connection loss before giving up on a reply. A controller
    that comes back while the target is still busy declares the old
    connection dead (the target closes it, though it may not have noticed
    yet), and the handshake waits until the request is done.
  - Store copies run again on the new connection. Nix commits each path once
    it has arrived whole, so they skip what arrived: a cut 60 s into a 100 s
    push cost the path in flight, about 40 s of copying.
  - The target waits 10 minutes, then shows a new code. A controller that
    closes the connection itself, at the end, after an error or on Ctrl-C,
    is gone for good, and the target is free at once: only timeouts and
    resets count as lost. A controller that is killed or crashes keeps the
    target waiting the 10 minutes. After `Finish` the target waits only the
    30 s shutdown grace, in case the controller missed `Finished`.
  - Before approval there is nothing to come back to: a pairing that breaks
    pairs again, with a new code.
- **Persistence** (not yet): a session journal (no secrets) in
  `$XDG_STATE_HOME/nix-pixie/sessions/`, so that a controller restart
  resumes too, with the handshake above. The agent would have to take back
  a controller by its pinned key rather than the endpoint id of a process
  that no longer exists.

### The operator's terminal

Implemented in `crates/nix-pixie/src/ui/`, for every controller command.

- **Live**, when stderr is a terminal and `TERM` isn't `dumb`: log lines
  scroll by above a region at the bottom that is redrawn in place. It shows a
  rule, the steps, another rule, and what the operator is told or asked right
  now. The steps are known from the start (`□`), spin while running and end
  as `▣` (done), `✗` (failed) or `–` (turned out not to apply, e.g. no
  address to check the first boot at), with how long they took and a detail
  on what they do or did. The list is refined as more is known: the
  machine's optional steps and its hooks once it is approved, disk keys and
  the boot check once its configuration is evaluated.
- **Questions** are asked at the bottom of the region, with the cursor after
  them. Once answered, what was shown with the question, the question and the
  answer move up into the scrollback, which so reads as a transcript of log
  lines and decisions. If the panel and prompt don't fit, print them in full
  to scrollback before reading the answer instead of hiding any disks. At the end the region stays on the screen as the
  final summary, and the JSON result follows below it.
- **Plain** for pipes, files and the journal: a line per step as it starts
  (`▸ Send the system (into /mnt, zfs)`), everything said printed as it
  comes, no colour, nothing redrawn, and Nix's own output on stderr as
  before. The VM tests run this way, except `vm-install-hooks`, which runs
  the controller on a pty with `TERM` set and presses Enter for the boot
  check.
- **One owner of stderr.** Tracing writes through the console
  (`ui::log_writer`, installed by `main.rs`): a log line clears the region,
  is printed, and the region is drawn again below it. A thread draws the
  spinner and reads stdin. Step lines are cut to the terminal's width and
  what is said is wrapped, so every row is accounted for; the region never
  takes more than the terminal's height minus a row, and a long list shows a
  window around the running step. Redraws use synchronized output where the
  terminal knows it.
- **stdin is never read blocking.** A blocking read can't be cancelled: the
  process couldn't exit while one waits, and it would take the next line
  from a hook that reads the terminal itself. stdin is polled, and read only
  while somebody waits for a line, or to drop a line typed while nobody
  asked. On a terminal that line was echoed into the region (which is redrawn
  a row lower), and a stray `y` mustn't answer the next question; before a
  question, what was typed ahead is flushed as well. Input from a pipe or a
  file is a script's answers and kept in order. Only the foreground process
  drops input; in the background, reading the terminal would stop it.
- **Hooks and passphrase prompts** get the terminal to themselves
  (`ui::suspend`): the region is cleared and neither drawn nor is stdin read
  until they are done. A hook's output follows a line naming it.
- **Nix's progress.** On a live console, `nix build` and `nix copy` run with
  `--log-format internal-json` and stdin from `/dev/null` (so Nix never asks,
  e.g. about a flake's `nixConfig`). Their activities add up to the running
  step's detail the way Nix's own progress bar adds them up (`actBuilds`,
  `actCopyPaths`, the bytes of `actCopyPath`, from `resProgress` and
  `resSetExpected`), followed by the newest build, copy or download. Errors
  are printed as Nix wrote them, warnings become log lines, everything else
  is logged at debug level.
- **Why not a full-screen TUI (yet).** An alternate screen gives up the
  scrollback, which is the transcript, and copy and paste with it. It would
  have to be left for every hook that needs the terminal (agenix-rekey with
  a YubiKey PIN) and every passphrase prompt, and it is a second front end
  to keep apart from the scriptable one. The inline region gets the steps,
  the progress and the questions where the operator looks, and degrades to
  plain lines by itself. A full-screen view earns its keep once several
  machines are installed at once.

## 4. Store push (no tmpfs, no pull)

### Implemented: stock Nix worker protocol (no plugin)

`crates/nix-pixie/src/{push,store}.rs`, `checks.vm-push`.

- **Controller:** after approval, `PrepareStore { root }` asks the target to
  check `root`. Then `nix copy --no-check-sigs --to unix://<socket>` runs
  against a socket in a fresh 0700 directory (`$XDG_RUNTIME_DIR` or `/tmp`).
  Every connection on it becomes a QUIC stream on the paired session, starting
  with a `StreamRequest::Store { root }` header. `--no-check-sigs`: paths the
  controller built itself carry no signatures, and the target trusts the
  paired, approved controller. The socket's directory keeps other local users
  away from the target's root-level daemon.
- **Target:** for each stream (only after approval), `nix --store
  local?root=<root> daemon --stdio --force-trusted` (needs the
  `daemon-trust-override` experimental feature), piped through fixed small
  buffers. QUIC flow control keeps the controller from getting ahead of the
  disk.
- **Never into RAM:** `check_root` finds the filesystem that would hold
  `<root>/nix/store` in `/proc/self/mountinfo`. It refuses if that filesystem
  isn't mounted under `root` (e.g. `/mnt` not mounted, so the store would land
  in the live system), or is tmpfs, ramfs, overlay, squashfs or similar.
- **Verified** (`checks.vm-push`): the agent's service is capped at
  `MemoryMax=192M` and receives a 512 MiB path plus `hello`'s closure, never
  restarted. Its memory peak sits at the limit, which is page cache from the
  disk writes being reclaimed. A mutation that makes the agent hold 300 MiB
  triggers the OOM killer and fails the test, so the setup does catch
  buffering. Also pushes a whole NixOS system: 570 paths, 1.5 GiB in about
  30 s between test VMs (virtual disks and network).
- Checked before pairing: every path to push is valid in the local store.

### Later: nix-grpc-store

Worth adding as a second transport if the worker protocol's per-path round
trips hurt (high RTT, e.g. WAN). On a LAN they don't (see the numbers above).

- **Target:** `nix daemon --store local?root=/mnt` on a private socket, with
  `nix-grpc-daemon --proxy-socket … --client-ca <session CA> --trust-clients`
  in front.
- **Controller:** the iroh stream forwarded to a local TCP port; `nix copy --to
  'grpc://127.0.0.1:P?…'` using our own `nix` wrapped with the plugin
  (`nix-grpc-store.lib.wrapNix`), independent of the user's Nix version.
- mTLS on top of iroh, because the controller-side forward is a localhost TCP
  port that other local users could reach.
- **Gains:** batched path-info queries, pipelined NAR transfer, zstd.

### Restricted to one closure

Push means the target never gets read access to the controller. It receives
exactly the closures the controller sends: the diskoScript closure into
tmpfs, and the toplevel plus `pixie.extraClosures` into `/mnt`.

### No substitution on the target

Dropped: having the target fetch paths from a binary cache it can reach
first (`nix copy --from <cache>`), the controller pushing the rest. Devices
on a bench or a factory floor should need neither DNS nor a cache; the
controller serving its own store over the session, compressed, is what they
get.

### Still to verify

- `nix-grpc-daemon` doesn't buffer whole NARs (once that transport exists; the
  stock daemon is verified above).
- Paths larger than the test's 512 MiB (multi-GiB container images) on real
  hardware.
- Lix and Determinate Nix as the controller's Nix (`nix copy` runs with the
  user's Nix).
- The installer's Nix writes the `/mnt` store DB. Confirm the DB schema works
  with older Nix and Lix on the installed system. nixos-install has the same
  property, but check it anyway.

### Install

`nixos-install --system <toplevel> --no-root-passwd --no-channel-copy`. The
path is already valid in `/mnt`, so it only sets the profile and runs
`switch-to-configuration boot` in the chroot. Verified in `checks.vm-install`:
the installed system's store holds exactly the system's closure, so nothing
was copied again or added. The chroot bind-mounts `/dev`, so the by-pixie link
resolves for `grub-install`.

## 5. Disks

Implemented in `crates/nix-pixie/src/{plan,system,install,disko}.rs`,
`nix/nixos/disks.nix`, `lib.pinnedDisk`; tested by `checks.vm-disko`.

The configuration's own `disko.devices.disk` says which disks exist; there
is no separate role list that could disagree with it. The controller
evaluates each disk's `device` (unset ones as `null`) and classifies it:

| Device in the disko config | Mode | What happens |
|---|---|---|
| `nix-pixie.lib.pinnedDisk ./disks.json "main"`, and the machine has `disks.file` | pinned | The operator chooses (or keeps the recorded disk). The controller writes `{ "main": "/dev/disk/by-id/…" }` to `disks.file`, `git add`s it, re-evaluates, and checks that the configuration now uses it. |
| `/dev/disk/by-pixie/<role>` | agnostic | The operator chooses; the agent links the disk there before disko. One configuration installs many machines. |
| anything else (`/dev/disk/by-id/…`, `/dev/<name>`) | fixed | Must exist on the target. Not choosable. |

### Choosing

- `--disk ROLE=DISK`: DISK is a kernel name (`nvme0n1`, `/dev/nvme0n1`), a
  `/dev/disk/by-id` name, or a serial number. Roles are checked before
  pairing when `--machine` is given.
- Order: fixed devices, then `--disk`, then the exact recorded by-id paths,
  then disk selection rules, then a last open role with exactly one free disk.
  A missing pin is not an unassigned role: only an explicit `--disk` can
  replace it. Ambiguous choices ask on a terminal; under `--yes` they fail.
  When publishing pins, compare every existing entry in the checkout to the
  evaluated devices: an untracked file is invisible to a Git flake. Create
  the first file without replacing a concurrent writer; lock an existing
  file and check that it's still the same inode before updating it.
- Never chosen: disks that are mounted or swapped (the installer's own boot
  medium among them), read-only, empty card readers, or disks without a
  Linux disk sequence number. Exception for mounts: an exact match for the
  disk, layout and mounts observed **after successful disko** on the same
  boot. The agent records those snapshots and the Linux boot ID in its tmpfs
  state directory, which survives agent restarts (`RuntimeDirectoryPreserve`).
  Neither a failed attempt nor a reused kernel device name grants permission
  to format a mounted disk.
- Refused before building: a disk that is not being formatted but already
  carries a GPT partition label or ZFS pool name the layout creates (e.g. a
  disk from an earlier install with the same layout). disko finds its
  partitions and pools by name, so it could mount the old partition: the
  system would land on the wrong disk and the boot loader on the new one.
  `checks.vm-disko` hit exactly that before the check existed. The agent
  repeats the check right before disko, in case a disk was attached since
  the inventory.
- GRUB can write to whole disks independently of disko. Check all effective
  `boot.loader.grub.mirroredBoots.*.devices` (including `grub.devices`)
  against the chosen disks, ignoring only `nodev`. The plan keeps the exact
  paths, adjusted for pin replacements. Even a change to GRUB alone after
  disk selection must fail before erasure. After copying the system, the
  agent rechecks the approved disk identities, by-id aliases and role links
  before allowing `nixos-install`.
- Pinned mode records the most descriptive by-id name (model and serial)
  over opaque ones (`wwn-`, `nvme-eui.`). A disk without any by-id name
  can't be pinned; use agnostic mode.

### Order of operations

Evaluate, choose, record pins, build the disko script **and** the system.
The build evaluates all derivations and the configuration facts in the same
`nix eval`, checks the complete plan (including new or removed disks), then
builds those immutable derivations. This applies to the first attempt as
well as retries: a hook, or another install, may have changed the checkout
since disk selection. Pending hook files are checked against the mounts
and ownership rules before asking permission to erase (`checks.vm-preflight`).
The operator sees the selected devices, identifiers and recognised data:

- only empty disks: `y/N`, or `--yes`
- any disk with a partition table or signatures: `y/N` as well, since the
  operator approved this very machine moments ago and typing its name again
  added friction, not safety. Its contents are listed. Without a terminal
  it takes `--wipe`; `--yes` alone refuses.

Then the disko script (`system.build.diskoScript`, which destroys without
prompting) goes into the installer's live store. Both when preparing role
links and immediately before spawning disko, the agent compares selected
disks to the inventory it sent at pairing. This includes `DISK-SEQ`, by-id
aliases, serial, size, partition geometry, signatures, UUIDs and mounts.
It checks all disks for name clashes, probes apparently empty devices with
`wipefs --no-act`, and checks the role links before execution. This does not
identify arbitrary data without signatures or lock out physical hotplug.
The system is then pushed into `disko.rootMountPoint`.

### The by-pixie path after the install

- Some options keep using the disk path after the install. The main one is
  BIOS GRUB: disko puts the device of a disk with an EF02 partition into
  `boot.loader.grub.devices`, so every `nixos-rebuild` runs `grub-install`
  on it (checked in `checks.eval-disks`).
- `nixosModules.default` (installed system) recreates
  `/dev/disk/by-pixie/<role>` with a udev rule. A helper recognises the disk
  by its partitions' GPT labels (the kernel's `PARTNAME`), using the labels
  disko actually assigned. They are evaluated, never reconstructed, since
  disko hashes labels longer than 36 characters.
- Only agnostic disks need the module. The controller refuses a
  configuration with by-pixie devices that doesn't import it (its facts say
  whether `system.build.nixPixieDiskRules` exists), before pairing if it can
  evaluate the configuration then, else right after approval. Pinned mode is
  exempt: its by-pixie fallback only lasts until the pins are recorded,
  which happens before the build.
- Disks without a GPT can't be recognised; an assertion says so.
- Two disks with the same labels (e.g. one moved over from another machine
  with the same configuration) both claim the link, and udev picks one.
  Documented, not detected.
- **VERIFY** layouts beyond plain GPT + ext4: ZFS vdevs, mdadm, LUKS. disko
  mounts by partlabel, so they should work.

### Encryption

disko reads encryption keys from files on the target (LUKS `passwordFile`
and `settings.keyFile`, ZFS `keylocation = "file://..."`) or asks on its own
terminal (`askPassword`, `keylocation = "prompt"`). The agent runs disko
without a terminal, so only files work:

- The configuration's facts list its LUKS devices and ZFS key locations;
  the controller works out which key files disko reads. Each must be under
  `/tmp` or `/run`.
- Refused, before pairing when `--machine` is given, each with what to
  configure instead: `askPassword` (use `passwordFile`; when *creating* a
  device disko always reads the passphrase from its stdin, so the agent
  can't answer it, and feeding stdin would also feed other tools' questions,
  e.g. mdadm's), `keylocation = "prompt"` (create from a file and switch
  with `postCreateHook = "zfs set keylocation=prompt <dataset>"`, as in
  disko's own example). Raw or hex ZFS keys need a hook.
- Keys come from hooks first: `$PIXIE_OUT/disk-keys/<path>` is the key
  disko reads at `<path>` on the target, from hooks that run up to `disks`.
  Those can be what can't be typed: LUKS `additionalKeyFiles`, raw (32
  bytes) and hex (64 digits) ZFS keys; each is checked for what reads it,
  and keys nothing reads are dropped, not sent. Whatever no hook provided,
  the controller asks for on the terminal, twice and without echo (ZFS: 8
  to 512 characters), after the disk plan and before the build, so the
  build runs unattended. Without a terminal, missing keys are an error;
  without hooks, that is known before pairing.
- `RunDisko` carries the key files. The agent writes them 0400 only to tmpfs
  or ramfs (checked against mountinfo). After disko they stay available to
  hooks until `Finish` or session teardown. On failure they are cleaned up
  immediately. `KeyFile` zeroizes its contents on drop and never shows them
  in `Debug` output. tmpfs alone does not prevent swapping.
- The installed system asks for the passphrase on its console at boot; the
  controller says so while it waits for the host key.

### Facter in fleet mode

Use `{id}` paths for per-device reports, or share a baseline with `missing`
or `compare`. Concurrent first writers publish a complete file with an atomic
hard link, never overwriting an existing baseline. `controller pair --flake`
applies the same policy and exclusions, but skips a path requiring a device
ID and reports the reason.

### Writing to the repo

- Pins, public keys, reports and encrypted hook outputs use checkout-relative
  paths without symlinks or `.git` components. `openat2` pins existing files;
  directory descriptors anchor temporary files, atomic publication and cleanup.
  `git add` uses literal pathspecs, because flakes ignore untracked files.
  This handles concurrent writers, not hostile code running as the same user.
- It **never commits**, but does not roll back these writes on failure or refusal.

## 6. Hooks

Implemented in `crates/nix-pixie/src/hooks.rs`, declared in `nix/options.nix`;
tested by `checks.vm-install-hooks` and unit tests.

Hooks are programs from the user's flake that **run on the controller**, in
the repository, at points of the install.

- **Declaration:** `hooks.<name>` for every machine and
  `machines.<name>.hooks.<name>` per machine. A machine's hooks get the
  global ones as defaults, option by option, so it can change one setting
  or drop a hook with `enable = false`. Each has `command` (a package of the
  flake, by name or attribute path, or any installable with `#`), `args`,
  `after` and `before`.
- **Ordering: a DAG, not phases.** `after` and `before` name other hooks or
  the install's own steps, which are nodes of the same graph in their fixed
  order: `approve`, `facter`, `host-key`, `disks`, `build`, `format`,
  `copy`, `install`, `secure-boot`, `finish`, `boot`. So `after = [ "host-key" ]; before =
  [ "build" ]` places a hook between the two, and hooks can order each
  other. Every hook comes after `approve` (it needs an approved target) and
  runs as early as its constraints allow; ties go by name. Unknown names,
  hooks named like steps and cycles are refused as soon as the machine is known.
- **Resolved once:** before pairing with `--machine`, otherwise after approval.
  Evaluate each distinct installable once, at most two at a time, and build
  all hooks together. Temporary `--out-link` prefixes retain hook programs
  and system closures independently until the controller finishes. A hook
  that changes the repository can't change what other hooks run. Hooks must
  be packages, not apps.
- **Contract:**
  - cwd: the repository (the local flake). Hooks that change it must
    `git add` what the build needs, as `agenix rekey --add-to-git` does.
  - stdin: the operator's terminal, not data: rekeying may need a
    YubiKey PIN or touch. The live console steps aside while a hook runs.
    stdout goes to the controller's stderr, since the controller's stdout
    is its JSON result. Each hook gets its own process group and, when the
    controller owns the foreground terminal, foreground access. Cancellation
    kills that group before reaping its leader, then restores the terminal.
    Detached jobs and commands already running on the target aren't part of
    the group. PTY and descendant tests exercise this in `tests/lifecycle.rs`
    and `tests/hooks.rs`.
  - `$PIXIE_CONTEXT`: a JSON file with the hook's name and step, the
    machine, configuration and flake, the target (id, label, inventory),
    and what is known so far: the pulled host key (from `host-key`), the
    disk plan (`disks`), the system (`build`), the mounted root (`format`
    to `install`).
  - `$PIXIE_OUT`: an empty directory for what the hook produces (anything
    else in it is refused as a typo):
    - `disk-keys/<path>`: keys for disko (see Encryption), from hooks up to
      `disks`.
    - `host-key`: push mode's private host key (OpenSSH, no passphrase),
      from a hook before `host-key`. The agent keeps it where a generated
      key would be and derives the public half with `ssh-keygen -y`; from
      there it is pull mode (recorded, installed, checked after boot).
    - `files/<path>`: into the installed system at `<path>`, root-owned
      with their permission bits (never setuid, setgid or sticky), at most
      15 MiB in all.
    Outputs that come too late (disk keys after `disks`, a host key after
    `host-key`), two hooks providing the same key, and a host key when the
    mode isn't push are errors.
  - Files for the installed system from before `format` wait until the
    root is mounted; after `finish` there is no target any more, and
    producing files is an error.
    The agent refuses paths that leave the root, also through symlinked
    directories inside it (NixOS's `/etc/static`); the controller refuses
    paths the installed system's mounts would hide (bind mounts) or lose
    (a tmpfs), naming the path to write instead.
  - Both live in a private directory, removed after each run.
  - A non-zero exit asks the operator whether to run the hook again, with
    fresh outputs (a mistyped PIN, a YubiKey that timed out); without a
    terminal, or when they say no, it aborts the install. Evaluating and
    building the configuration are offered again the same way, so it can be
    fixed in another terminal while the target waits. Every build checks the
    plan again. The JSON result tracks actual hook starts, not just which
    steps were reached. `--then stay` skips `finish` and `boot`. Finish hooks
    run after disconnect so they can't delay shutdown. `bootCheck = "hooks"`
    requires a hook after `boot` and bounds that group by `--boot-timeout`.
- **Secret hygiene:** hook output never goes through a Nix build (which
  would put it in a world-readable store), is never logged, and never
  touches the target's `/nix/store`. Placed files are zeroized in memory
  and redacted from `Debug` output.
- **Presets:** `lib.hooks.agenixRekey { command ? "agenix-rekey"; }` runs
  `agenix rekey --add-to-git` after `host-key` and before `build`; the
  command is a package in the user's flake, e.g. `config.agenix-rekey.package`
  from agenix-rekey's flake-parts module. The configuration reads the
  pulled key with `age.rekey.hostPubkey = nix-pixie.lib.agenixRekey.hostPubkey
  ./<hostKey.publicKeyPath>;`. Until the first install recorded it, that
  leaves agenix-rekey's own default (a dummy key it warns about), so the
  configuration evaluates and builds before, like `lib.pinnedDisk` for
  disks.
- **Programs on the target** (`"$PIXIE" target exec [--chroot] -- PROGRAM
  ARGS…`, from `approve` until `finish`): `$PIXIE` is the controller's own
  binary, so the two always match. While a hook runs, the controller listens
  on a socket in the hook's private directory (`$PIXIE_TARGET`). For each
  request it checks that the program is a file in the Nix store, copies its
  store path with the closure to the target (the live store, or with
  `--chroot` the store under the mounted root, which only exists from
  `install` on), and sends `Exec` on the control stream. The target runs it
  without a shell, without input and with only `HOME`, `LANG` and a `PATH`
  that leads nowhere, so nothing but the closure counts and the installer's
  tools can't leak in: the same program behaves the same on every target.
  With `--chroot` it runs through `nixos-enter` (mounts, activation for
  `/etc`) and the installed system's own `env -i`. stdout and stderr come
  back as separate frames and the exit code as the hook's command's own, so
  hooks use it like a local command. No nix-grpc-store needed: the Nix
  daemon protocol over a QUIC stream that pushes the system does this too.
- **Not yet:**
  - `nix-pixie wait "…"` (wait mode with a notification)
  - a `result.json` (e.g. asking for a rebuild)
  - more presets: facter, sops

## 7. Installer image

**Built:** `packages.<system>.installer-iso` = `installation-cd-minimal` +
`nixosModules.installer` (agent, wired networking via networkd, firewall for
UDP 47011/47012/5353). Boots to tty1 with the pairing code, about 10 s after
the boot menu in QEMU.

**tty1** (implemented: `nix-pixie console`, `services.nix-pixie-agent.console`,
on in the installer) replaces the login prompt there with the agent's screen:
the code and the controller's command line, how the relay stands, the latest
messages, and a prompt for commands. It reads the agent's state over its
control socket (`control.sock` in the state directory, which only root can
enter), so either restarts without the other. Kernel messages go to tty12
(`setterm --msgredirect`) and the agent's output only to the journal, so
nothing scribbles over the screen; tty2 keeps its shell. Messages are what
the agent prints anyway, kept as a list (`screen.rs`), not a second channel
of its own.

**Controllers' codes at runtime** (implemented): `code CODE|default`, typed
on tty1 or a serial status terminal, or `nix-pixie code`, goes over the same
socket: the agent then waits for that controller instead of showing a code.
Kept in the state directory for the boot, and forgotten after three rejected
attempts, so it can't be guessed at for longer than a code of the agent's own.
For devices without a screen, the controller writes it to the serial port
(`--serial`), or it comes as the credential `pixie.code`.

**Status terminals on serial ports** (implemented): a USB gadget's port drops
what nobody read, so an empty line has the console write everything again; a
hang-up ends it, for systemd to open the port anew. A host that opens the
port echoes until it turns that off, and both ends echoing would loop: lines
with escape sequences, and lines the console wrote lately, aren't commands.
Answers name their command, so a program can tell its own.

**Relays at runtime** (implemented): `relay URL…|off|n0|default`, typed on
tty1 or as `pixie relay …` (`nix-pixie relay`, through `sudo` for the
ISO's user), goes over the same socket. The agent takes it only while it
waits for a controller, never while one pairs or is paired, which it
refuses: changing relays means a new endpoint (with the same key) and a new
code, since with relays or without them nameplates differ. The choice is
kept in the state directory, so a restarted agent keeps it until the next
boot.
`nixosModules.installer` works in any custom live image.
`services.nix-pixie-agent.relay.{enable,urls}` chooses the relays (§1); with
`openFirewall = false` and a relay in reach, the image opens no ports at
all.

**Stock live systems** (`packages.<system>.agent`): where only the
provider's NixOS ISO boots (Hetzner Cloud, say), the operator runs
`sudo nix --extra-experimental-features 'nix-command flakes' run
github:oddlama/nix-pixie#agent` on its console. That's the agent as
`nixosModules.agent` would run it, set up by a script:

- refuses to run without root (bash's `$EUID`, not `id`: a bare PATH must
  not make the check pass);
- appends the system profile and then its own tools (util-linux, kmod,
  OpenSSH, nixos-install, nixos-facter) to PATH. The system's `nix`, `zpool`
  (matching its kernel module) and `modprobe` win, also when started with a
  bare PATH (`systemd-run`);
- opens UDP 47011 and 47012 with `nixos-firewall-tool`, which handles both
  firewall backends. Not mDNS: mdns-sd answers unicast queries from any
  address, with more bytes than it got (RFC 6762 §11 says to ignore
  off-link queries). On the internet that is a reflector. Probes find the
  agent on a LAN anyway.

The system must bring Nix and, for the respective layouts, ZFS and mdadm's
udev rules; the stock NixOS ISO has all of them.

The agent's flags pass through (`… run github:oddlama/nix-pixie#agent --
--relay URL`). It waits at the relays like the installer, so the code alone
finds it; the open ports then are what gives a controller behind NAT a
direct path to a server with a public address, without any hole punching.

- Extends `installation-cd-minimal` and `netboot-minimal` and adds:
  - the agent service, plus agent UI on tty1 (pairing code, status, logs;
    done, see above)
  - getty on tty2+ for manual debugging
  - `nix-grpc-daemon` and `nixos-facter`

  disko itself isn't needed, because diskoScript comes from the controller.
- **Generic image** from our flake. The user's flake can build a **baked**
  image (controller key, match hints, extra modules).
- **PXE:** dnsmasq proxyDHCP + iPXE + HTTP. The controller writes the kernel
  command line with its key, so PXE implies baked mode. Caveats:
  - The netboot initrd holds the whole squashfs in RAM, so machines with less
    than about 2 GiB can't netboot. The ISO works.
  - After install, the controller stops answering that MAC so the machine
    doesn't loop back into the installer.
- **Secure Boot (Microsoft-signed NixOS expected around mid 2027):** a
  modified image can't carry Microsoft's signature, because the kernel command
  line and initrd change (`init=` differs). Plan:
  1. Keep the agent a **portable userspace program** that can run on the
     stock signed installer (or any live Linux). Example: a static binary plus
     payload on a second USB partition, started with one typed command.
     Secure Boot doesn't restrict userspace. This same portability is what the
     kexec and rescue-system path needs.
  2. Allow signing our image with user keys (shim/MOK, or lanzaboote keys).
  3. Lanzaboote key enrollment (implemented): systemd-boot enrolls the keys,
     never the installer. The controller checks Setup Mode before erasing
     (clearing the keys is a step in the firmware's settings, before the
     installer boots). By default (`secureBoot.prepareKeys = "install"`) the
     keys are made and staged during the install, after the boot loader:
     lanzaboote's own units, `generate-sb-keys` (`autoGenerateKeys`) and
     `prepare-sb-auto-enroll` (`autoEnrollKeys`), run inside the installed
     system (`nixos-enter`) as its first boot would run them. systemd-boot
     enrolls the staged `.auth` files on the first boot and resets before
     Linux starts, and both units skip themselves by their conditions from
     then on. The keys never leave the machine.
     - The script that runs them is built by the controller from
       `crates/nix-pixie/src/secure-boot-keys.nix` applied to the
       configuration (`nix eval --apply`, with the system's other
       derivations), so configurations need nothing of nix-pixie (hosts that
       deploy themselves may not even fetch it). It reproduces what systemd
       would do for these units: their command line, environment, a fresh
       runtime directory, `ConditionPathExists=`. Settings it doesn't
       reproduce (another user, more commands, other conditions, a command
       line with anything to expand) fail the evaluation, before erasing.
       Afterwards all expected paths must exist, even if a unit was skipped:
       a single existing `.auth` can suppress the whole unit. On failure the
       script removes the tracked outputs it created, not pre-existing ones.
       lanzaboote could offer such a script itself; then this would run it.
     - Why the install and not the first boot: the first boot ran Linux
       unverified and rebooted, so a disk unlocked by hand was unlocked
       twice, the first time into an unsigned initrd; and a failure of the
       preparation went unnoticed (sshd is only ordered after it).
     - What it costs: the keys are enrolled before the installed Linux has
       started once. If that first boot fails, the unsigned installer only
       boots again once the firmware's keys are cleared (shim-signed rescue
       media boot with Microsoft's keys, enrolled by default). Enrolling
       from the installer itself, as once considered, would put that risk
       before the install is even done; staging doesn't, the firmware stays
       in Setup Mode until the installed system's first boot.
     - `pkiBundle` must be on a filesystem the install writes to:
       `nixos-enter` mounts nothing of the system's own, so keys made below
       a bind mount (impermanence) or in memory would be hidden or gone at
       the first boot. Refused before erasing, pointing at the persistent
       path.
     - `"first-boot"` keeps lanzaboote's own way: the first boot prepares
       the keys and reboots (`autoReboot`), and the controller tells the
       operator so.
- **Version skew:** the protocol version is in DNS-SD TXT and in the handshake.
  The controller supports the current and previous protocol versions, so old
  USB sticks keep working.

## 8. Nix interface

### User-facing outputs

- `flakeModules.default`: the `pixie` option tree. It produces:
  - a `pixie` flake output: JSON-serialisable machine metadata plus attribute
    paths, which the controller evaluates
  - `packages.<system>.pixie` (controller wrapper with the flake baked in, so
    `nix run .#pixie` works)
  - `packages.<system>.pixie-installer-{iso,netboot}` (baked images)
- `lib.mkPixie { nixosConfigurations, config }`: the **source of truth**. The
  flake-parts module is a thin wrapper, so the two can't drift apart.
  - **Every configuration is a machine** of the same name (only the names
    are read, so nothing is evaluated); `machines.<name>.enable = false`
    leaves one out, and `machines.<name>.configuration` adds machines that
    install another configuration.
  - **`defaults`** is a module of machine options for every machine, which
    gets the machine's `name`. Its definitions get `mkDefault` priority at
    every leaf (below `mkIf`, which a `mkDefault` around it would hide), so
    a machine's own settings win option by option.
  - **Why not options of the NixOS configurations?** The controller reads
    this before pairing, without evaluating any configuration: matching a
    target by its hints would otherwise evaluate every configuration (and
    fail on any broken one), and a configuration that imports its facter
    report can't evaluate before the report is fetched, so the report's
    path can't come from it.
- `nixosModules.installer`: the agent side.
- `nixosModules.default`: installed-system side (by-pixie udev rule, so only
  agnostic disks need it; later host keys).
- `lib.pinnedDisk file name`: pinned mode's device for disko disk `name`,
  falling back to `/dev/disk/by-pixie/<name>` until one is recorded, so the
  configuration builds before the first install.
- Our own `packages.<system>.{pixie, installer-iso, netboot}` work standalone:
  `nix run github:…/nix-pixie -- controller --flake .`.
- **Unknown output `pixie`:** `nix flake check` warns about it. That's
  harmless, but document it.
- **No flakes in `nix.conf` needed:** the controller runs the operator's `nix`
  with `--extra-experimental-features 'nix-command flakes'`. A repository
  that isn't a flake gets a small `flake.nix` that re-exports its
  configurations (README, "Without flakes"); its configurations must
  evaluate purely.

### Option sketch

```nix
pixie = {
  controller.trustedKeys = [ "<endpoint-id>" ];   # for baked images
  defaults = { hostKey.mode = "pull"; };
  machines.web1 = {
    configuration = "web1";                       # nixosConfigurations attr
    match = { mac = [ "aa:bb:cc:dd:ee:ff" ]; dmiSerial = [ ]; };  # hints only
    disks.file = "machines/web1/disks.json";      # pinned mode
    facter.reportPath = ./machines/web1/facter.json;
    hostKey = { mode = "push"; source = "pass show hosts/web1/ssh_host_ed25519_key"; };
    hooks.pre-build = [ /* derivations */ ];
    extraClosures = [ ];
  };
};
```

### Our repo layout

- **One flake, no partition.** Inputs: nixpkgs, flake-parts, nci, devshell,
  treefmt-nix, disko (non-flake, only for the checks; later nix-grpc-store).
  All flake inputs follow our nixpkgs.
  A dev partition would only keep devshell out of consumers' lockfiles: nci
  already depends on treefmt-nix, and Nix fetches unused inputs lazily. Not
  worth the extra flake. Revisit if consumers complain about lockfile size.
- **The consumer-facing module never imports our dev modules** (nci, devshell,
  treefmt). Using `flakeModules.default` adds options, not tooling.

```
flake.nix
rust-toolchain.toml
Cargo.toml                        # workspace
crates/nix-pixie                  # the one binary
crates/nix-pixie-proto            # wire protocol, shared with tests
nix/lib.nix                       # mkPixie: source of truth
nix/flake-module.nix              # flakeModules.default, thin wrapper over lib
nix/options.nix                   # option tree shared by both
nix/nixos/                        # agent, installer, installed-system modules
nix/tests/                        # eval checks and NixOS VM tests
docs/
```

### Tests

NixOS VM tests are the backbone. They cover:

- controller + target over a private VLAN without internet (airgapped)
- RAM-limited target with a closure bigger than its RAM
- each pairing mode, including a MITM relay attempt that must fail
- a target with no open ports on another network, found at a relay and
  installed through it, then again over a direct path with the host key
  check (done: `checks.vm-relay`, with nixpkgs' `iroh-relay` in a VM)
- pinned and agnostic disks, and refusal of unplanned disko or GRUB writes
  (`checks.vm-disko` and `checks.vm-preflight`)
- control socket recovery after a failed UDP rebind (`checks.vm-rebind`)
- each disk layout installed and booted from its own disks, with the host
  key check (done: `checks.vm-install-<layout>`, layouts in
  `nix/tests/layouts.nix`, BIOS GRUB)
- the shipped installer ISO booted with UEFI, installing systemd-boot, the
  firmware then booting the disk (done: `checks.vm-iso-uefi`), and with
  lanzaboote: keys made and enrolled by the first boot, the second with
  Secure Boot on (done: `checks.vm-iso-secure-boot`)
- pull-mode rekey (agenix-rekey fixture)
- interrupted push + resume (done: `checks.vm-push` cuts the network
  during a push and interrupts a controller, `checks.vm-install-hooks`
  cuts it while a hook's program runs on the target)

Running them: `checks [PATTERN]` in the devshell builds the matching checks
`JOBS` at a time (default 2). Evaluating a VM test takes about 1.4 GiB, and
`nix flake check` evaluates all of them in one process, which needs more
memory than a busy machine has; `checks` evaluates each on its own first.
A layout test takes several minutes and about 3 GiB while it runs, depending
on the machine and cache state. The install tests fail
as soon as the install fails instead of waiting out their timeouts.

On a machine that is busy with other things, use `JOBS=1`. NixOS test VMs run
with `clocksource=acpi_pm`, a counter that wraps every 4.7 s. A VM that gets
no CPU for about that long (seen at a load of 28 on 16 cores) has a clock
that jumps backwards from then on: journald logs `Time jumped backwards`
every few seconds, noq warns `received a timestamp early than a previous
recorded time` thousands of times a second, and the transfer under way ends
with `connection lost: timed out`. That is the VM, not the install:
`vm-push` and `vm-install-ext4` failed like this once and passed unchanged
on a quiet machine.

## Future ideas

Not in v1. Recorded so the v1 design doesn't block them.

- **disko's own terminal.** Relaying it to the operator would make LUKS
  `askPassword` and ZFS `keylocation = "prompt"` work, which nix-pixie
  refuses today (keys come from files: hooks or the controller's
  terminal).

- **More of the relays.**
  - Controller codes through a relay: they would need a nameplate of their
    own, with the controller waiting at the rendezvous instead of the
    target.
  - The relays as an option of the `pixie` output, so a flake with its own
    relay doesn't need `--relay` on every command.
  - A relay of our own, as a NixOS module (nixpkgs has the `iroh-relay`
    package but no module), with an access token so it only serves its
    owner (`RelayMap::with_auth_token`).
  - Whether a displaced rendezvous (another endpoint connecting under the
    same id) comes back by itself is untested.
  - Checking the host key of a target behind NAT: only something on its
    network could, or the installed system dialing out.
- **Auto-approve.** Only for baked/PXE images (controller authenticated) and
  only for machines matching a pre-tag. Even then it stays per-machine opt-in,
  because a MAC/DMI match does not authenticate the hardware. Possibly gated
  on TPM endorsement-key attestation.
- **kexec / foreign live systems.** Run the portable agent on any live Linux
  (cloud rescue systems), bootstrapping `/nix` itself. Stock NixOS live
  systems are done (`packages.agent`).
