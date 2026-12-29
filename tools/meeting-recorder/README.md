# meeting-recorder

Records a meeting when asked to, never on its own: a key starts and stops
a recording. Each recording is tagged with niri-desk's current project
and waits on tmpfs for transcription. With its keep flag set, the audio
is also encrypted with age into a store on disk. The transcriber has a
private whisper server transcribe each recording into a transcript queue
on disk, telling apart "me" and "them".

The home-manager module `homeModules.meeting-recorder`
(`services.meeting-recorder`) installs it, writes its config, its niri
keys, its systemd units and its waybar module.

## Commands

| Command | Does |
|---|---|
| `toggle` | starts a recording, or stops the one in progress (`keys.toggle`) |
| `start`, `stop` | the two halves of `toggle` |
| `keep [on\|off\|toggle] [--id ID]` | changes the keep flag of the recording in progress, else of the latest one waiting (waybar click, `keys.keep`) |
| `status` | prints the queue's metadata as a JSON array |
| `waybar` | runs as the waybar custom module |
| `capture ID` | records until stopped; run by `meeting-recorder@ID.service` |
| `transcribe` | transcribes the queue until stopped; run by `meeting-transcriber.service` |

Errors of the commands run from a key or a click, and of the transcriber,
show up as desktop notifications.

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

The audio is 16-bit FLAC at `sampleRate`. The transcriber resamples and
mixes it down itself.

## Echo cancellation

Without a headset the mic picks up the remote side from the speakers.
The echo canceller is PipeWire's `module-echo-cancel` (WebRTC), hosted
for the recording's duration by a `pipewire -c` client process, so the
mic stays closed between recordings and the system's audio setup does
not change. It takes the sink's monitor as its reference (`monitor.mode`),
so meeting apps play to the ordinary sink. Noise suppression is off.

`echoCancel` chooses:

- `auto`: on, unless the default sink is a headset or headphones, by its
  `device.form-factor` or by the name of its device's active output route
  (a jack on a card that also drives speakers);
- `on`, `off`: always, never.

If the echo canceller does not come up, the recording goes on with the
plain mic and says so in a notification. The metadata records which mic
was used.

## Keep flag and the store

A new recording's keep flag comes from `keep`. It can be changed while
recording and while the recording waits for the transcriber, which leaves
a stopped recording alone for `transcriber.graceSeconds` first, enough
time to change one's mind after the meeting:

- set on a stopped recording: the audio is encrypted to `ageRecipients`
  into `storeDir` as `ID.flac.age`, with the metadata in plaintext
  beside it as `ID.json` (project and times, to find a recording without
  the key). A recording stopped with the flag set is stored at once.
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
- `state`: `recording`, `queued` (stopped, waiting), `processing`,
  which the transcriber sets while it works, or `transcribed`, when only
  the keep flag's encryption holds the entry back.
- `audio`: file name in the directory; `channels` names its channels in
  order.
- `mic`, `monitor`: the PipeWire nodes captured; null until capture is set
  up.
- `kept`: the encrypted copy once written; null otherwise.

Rules for the transcriber:

- Hold an exclusive `flock` on `$XDG_RUNTIME_DIR/meeting-recorder/lock`
  while changing an entry, and replace `meta.json` by rename.
- Take only `queued` entries whose `ended_at` lies at least the grace
  period (`transcriber.graceSeconds`) in the past; set `processing` to
  claim one.
- The keep flag can change until the entry is removed: read it when done.
- Remove the directory when done, unless `keep` is true and `kept` is
  still null (encryption pending or failed). The recorder removes an
  entry only when its capture failed before writing any audio.

## Transcriber

`meeting-transcriber.service` polls the queue every few seconds and
takes the oldest `queued` recording whose grace period is over:

1. ffmpeg decodes the audio to 16 kHz; the two channels are averaged into
   one, so whisper hears both sides of the conversation together.
2. The mix goes to the whisper server (`transcriber.url`,
   `/v1/audio/transcriptions`, `response_format=verbose_json`) as 16-bit
   WAV in pieces of about `chunkSeconds`, each cut in the quietest half
   second within 30 seconds of its nominal end, so that no upload hits the
   server's size limit or timeout and words are rarely split. The answer's
   segments have times relative to the piece; the piece's offset is added.
3. Each segment is labelled `me` or `them` by whichever channel has the
   higher RMS level over the segment's span; a tie goes to `them`.
4. The transcript is written into the transcript queue; the entry becomes
   `transcribed` and is removed under the rules above. A kept recording
   whose encryption had failed is encrypted again first.

The audio never leaves tmpfs except to the whisper server and, when kept,
encrypted into the store.

Languages: the project's entry in `transcriber.projectLanguages`, else
`transcriber.languages`. A single language is passed to whisper. With
several, the request asks for `auto`, whisper's language detection, which
picks one language per piece: whisper-server takes one language per
request, and without one it assumes English, translating the rest.

Failures (server down, decoding) put the recording back in `queued` and
retry after a minute, doubling the wait up to half an hour; a restart of
the service retries at once. The first failure of a recording is a
notification, and so is the success after it.

A recording still without a transcript 24 hours after it ended is given
up, with a notification: unkept audio is deleted then regardless, and of
kept audio only the encrypted copy in the store remains. A recording whose
keep flag is set but whose encryption has not succeeded is never deleted;
a failed encryption is a notification too, and is retried like a
transcription. The whole queue is on tmpfs, gone at logout or reboot
anyway.

## waybar

The module shows the recording in progress, else the latest stopped one
still in the queue, with its keep flag (💾 keep, 🗑️ discard); a click
toggles that flag. `+N` counts older ones. The project is only in the
tooltip, to keep the module narrow. Its CSS classes are the stage
and `keep` or `discard`:

| Class | Text | Stage |
|---|---|---|
| `recording` | `⏺ 12:34` | recording, time since the start |
| `grace` | `⏸ 04:12` | stopped, time left of the grace period |
| `queued` | `⏳` | waiting for the transcriber |
| `processing` | `✍` | being transcribed |
| `transcribed` | `🔒` | transcribed, the kept audio not stored yet |

## Transcripts

The transcript queue: `transcriber.transcriptDir`
(`~/.local/share/meeting-transcripts` by default), persisted, one
directory per recording named by its id (`-2`, `-3`... if taken), created
complete by rename; names starting with a dot are being written. Nothing
removes them: whatever reads them deletes them, or the human does. Each
holds:

`transcript.txt`, for reading: a header, then a line per turn, with the
time from the start of the recording:

```
Meeting 20261222-140512, project swan-lake
2026-12-22 14:05 to 14:52

[0:00:00] me: Hello, this is a short test of the meeting transcriber.
[0:00:06] them: And this is the other side answering.
```

`transcript.json`, version 1:

```json
{
  "version": 1,
  "id": "20261222-140512",
  "project": "swan-lake",
  "started_at": "2026-12-22T14:05:12.335+01:00",
  "ended_at": "2026-12-22T14:52:40.114+01:00",
  "languages": ["en"],
  "model": "whisper-large-v3-turbo",
  "transcribed_at": "2026-12-22T14:53:31.020+01:00",
  "segments": [
    {
      "start": 0.0,
      "end": 3.15,
      "speaker": "me",
      "level_db": { "me": -20.9, "them": -120.0 },
      "text": " Hello, this is a short test of the meeting trans"
    },
    {
      "start": 3.15,
      "end": 5.06,
      "speaker": "me",
      "level_db": { "me": -20.3, "them": -120.0 },
      "text": "criber."
    }
  ]
}
```

- `id`, `project`, `started_at`, `ended_at`: the recording's, from
  `meta.json`.
- `languages`: the meeting languages the transcription used.
- `segments`: in order; `start`, `end` in seconds from the start of the
  recording; `speaker` `me` or `them`; `level_db` each channel's RMS
  level over the segment in dBFS, floored at -120, the basis of the label.
- `text`: as whisper gave it. A segment can end in the middle of a word: a
  leading space starts a new word, so joining the texts as they are gives
  the running text, as `transcript.txt` does within a turn.
