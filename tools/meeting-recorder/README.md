# meeting-recorder

Records a meeting when asked to, never on its own: a key starts and stops
a recording. Each recording is tagged with niri-desk's current project
and waits on tmpfs for transcription. With its keep flag set, the audio
is also encrypted with age into a store on disk.

The home-manager module `homeModules.meeting-recorder`
(`services.meeting-recorder`) installs it, writes its config, its niri
keys, its systemd unit and its waybar module.

## Commands

| Command | Does |
|---|---|
| `toggle` | starts a recording, or stops the one in progress (`keys.toggle`) |
| `start`, `stop` | the two halves of `toggle` |
| `keep [on\|off\|toggle] [--id ID]` | changes the keep flag of the recording in progress, else of the latest one waiting (waybar click, `keys.keep`) |
| `status` | prints the queue's metadata as a JSON array |
| `waybar` | runs as the waybar custom module |
| `capture ID` | records until stopped; run by `meeting-recorder@ID.service` |

Errors of the commands run from a key or a click show up as desktop
notifications.

## Capture

`start` asks niri-desk for the project, creates the recording's queue
entry and starts the systemd user unit `meeting-recorder@ID.service`;
`stop` stops the unit and waits for it. The unit runs one `pw-record`
stream with two channels and no automatic links, and links it by hand:

- channel 0 (`me`) from the default source, or from the echo canceller in
  front of it;
- channel 1 (`them`) from the default sink's monitor, what the remote
  side sounds like.

Both channels go through one stream, so they are aligned sample by
sample. Each takes one port of its device (front-left or mono): summing
a stereo pair of the same signal would double its level. The default
devices are read once, at the start; switching devices mid-meeting is not
followed.

The audio is 16-bit FLAC at `sampleRate` (48 kHz by default, PipeWire's
usual rate). The transcriber resamples and mixes it down itself.

## Echo cancellation

Without a headset the mic picks up the remote side from the speakers.
The echo canceller is PipeWire's `module-echo-cancel` (WebRTC), hosted
for the recording's duration by a `pipewire -c` client process, so the
mic stays closed between recordings and the system's audio setup does
not change. It takes the sink's monitor as its reference (`monitor.mode`),
so meeting apps play to the ordinary sink. Noise suppression is off.

`echoCancel` chooses:

- `auto` (default): on, unless the default sink is a headset or
  headphones: its node's or device's `device.form-factor` is `headset`,
  `headphone`, `hands-free` or `handset`, or the device's active output
  route is named like headphones (a jack on a card that also drives
  speakers);
- `on`, `off`: always, never.

If the echo canceller does not come up, the recording goes on with the
plain mic and says so in a notification. The metadata records which mic
was used.

## Keep flag and the store

A new recording's keep flag comes from `keep` (default true). It can be
changed while recording and while the recording waits for the
transcriber:

- set on a stopped recording: the audio is encrypted to `ageRecipients`
  into `storeDir` (default `$XDG_DATA_HOME/meeting-recorder`) as
  `ID.flac.age`, with the metadata in plaintext beside it as `ID.json`
  (project and times, to find a recording without the key). A recording
  stopped with the flag set is stored at once.
- cleared: the stored copy is deleted again.

Only public keys are used: a YubiKey recipient (`age1yubikey1...`) needs
`age-plugin-yubikey`, not the key. Decrypting is
`age --decrypt -i <(age-plugin-yubikey --identity) ID.flac.age`.

Stored audio stays until deleted by hand.

## Queue

The transcriber's input, on tmpfs:
`$XDG_RUNTIME_DIR/meeting-recorder/queue/ID/`, one directory per
recording, holding `audio.flac` and `meta.json`. Directories whose names
start with a dot are being created; ignore them.

`meta.json`, version 1:

```json
{
  "version": 1,
  "id": "20261222-140512",
  "project": "swan-lake",
  "started_at": "2026-12-22T14:05:12.335+01:00",
  "ended_at": "2026-12-22T14:52:40.114+01:00",
  "state": "queued",
  "keep": true,
  "audio": "audio.flac",
  "sample_rate": 48000,
  "channels": ["me", "them"],
  "mic": { "node": "meeting-recorder-20261222-140512-aec-source", "echo_cancel": true },
  "monitor": { "node": "alsa_output.pci-0000_00_1f.3.analog-stereo", "echo_cancel": false },
  "kept": "/home/user/.local/share/meeting-recorder/20261222-140512.flac.age"
}
```

- `id`: the local start time, `-2`, `-3`... on a clash; also the
  directory's name.
- `project`: niri-desk's project at the start; null if niri-desk did not
  answer.
- `ended_at`: null while recording.
- `state`: `recording`, `queued` (stopped, waiting), or `processing`,
  which the transcriber sets while it works.
- `audio`: file name in the directory; `channels` names its channels in
  order.
- `mic`, `monitor`: the PipeWire nodes captured; null until capture is set
  up.
- `kept`: the encrypted copy once written; null otherwise.

Rules for the transcriber:

- Hold an exclusive `flock` on `$XDG_RUNTIME_DIR/meeting-recorder/lock`
  while changing an entry, and replace `meta.json` by rename.
- Take only `queued` entries; set `processing` to claim one.
- The keep flag can change until the entry is removed: read it when done.
- Remove the directory when done, unless `keep` is true and `kept` is
  still null (encryption pending or failed). The recorder removes an
  entry only when its capture failed before writing any audio.
