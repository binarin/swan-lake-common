//! What capture needs to know about the PipeWire graph, read from `pw-dump`
//! and `pw-link` output: the default devices, whether the output is a
//! headset, the ports to link. Nothing here talks to PipeWire.

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

#[derive(Debug, Default)]
pub struct Graph {
    objects: Vec<Value>,
}

impl Graph {
    pub fn from_dump(json: &str) -> Result<Self> {
        let objects = serde_json::from_str::<Vec<Value>>(json).context("parsing pw-dump")?;
        Ok(Self { objects })
    }

    fn props(object: &Value) -> Option<&serde_json::Map<String, Value>> {
        object.pointer("/info/props")?.as_object()
    }

    fn default_node(&self, key: &str) -> Option<String> {
        let metadata = self.objects.iter().find(|o| {
            o["type"] == "PipeWire:Interface:Metadata" && o["props"]["metadata.name"] == "default"
        })?;
        let entry = metadata["metadata"]
            .as_array()?
            .iter()
            .find(|e| e["key"] == key)?;
        // A JSON value comes inlined, or as a string on older pw-dumps.
        let value = match &entry["value"] {
            Value::String(s) => serde_json::from_str(s).ok()?,
            v => v.clone(),
        };
        value["name"].as_str().map(str::to_owned)
    }

    pub fn default_sink(&self) -> Result<String> {
        self.default_node("default.audio.sink")
            .ok_or_else(|| anyhow!("PipeWire has no default sink"))
    }

    pub fn default_source(&self) -> Result<String> {
        self.default_node("default.audio.source")
            .ok_or_else(|| anyhow!("PipeWire has no default source"))
    }

    fn node(&self, name: &str) -> Option<&Value> {
        self.objects.iter().find(|o| {
            o["type"] == "PipeWire:Interface:Node"
                && Self::props(o).and_then(|p| p.get("node.name")) == Some(&Value::from(name))
        })
    }

    fn object(&self, id: u64) -> Option<&Value> {
        self.objects.iter().find(|o| o["id"].as_u64() == Some(id))
    }

    /// Whether the sink plays into a headset or headphones, so the mic does
    /// not hear it: by the form factor of the node or its device, or by the
    /// name of the device's active output route (a headphone jack on a card
    /// that also has speakers).
    pub fn is_headset(&self, sink: &str) -> bool {
        const FORM_FACTORS: [&str; 4] = ["headset", "headphone", "hands-free", "handset"];
        let Some(node) = self.node(sink) else {
            return false;
        };
        let node_props = Self::props(node);
        let device = node_props
            .and_then(|p| p.get("device.id"))
            .and_then(Value::as_u64)
            .and_then(|id| self.object(id));
        let device_props = device.and_then(Self::props);
        let form_factor = [node_props, device_props].into_iter().flatten().any(|p| {
            p.get("device.form-factor")
                .and_then(Value::as_str)
                .is_some_and(|f| FORM_FACTORS.contains(&f))
        });
        if form_factor {
            return true;
        }
        let profile_device = node_props
            .and_then(|p| p.get("card.profile.device"))
            .and_then(|d| d.as_u64().or_else(|| d.as_str()?.parse().ok()));
        let routes = device
            .and_then(|d| d.pointer("/info/params/Route"))
            .and_then(Value::as_array);
        routes.into_iter().flatten().any(|route| {
            route["direction"] == "Output"
                && profile_device.is_none_or(|d| route["device"].as_u64() == Some(d))
                && ["name", "description"].iter().any(|k| {
                    route[k].as_str().is_some_and(|s| {
                        let s = s.to_lowercase();
                        s.contains("headphone") || s.contains("headset")
                    })
                })
        })
    }
}

/// The port to take one channel from, among `pw-link -o`'s lines
/// (`node:port`): a source's capture ports, or a sink's monitor ports. The
/// front-left or mono port when there is one; a single port, not a sum of
/// all, so a stereo pair of the same signal does not double in level.
pub fn pick_output_port(listing: &str, node: &str, monitor: bool) -> Option<String> {
    let prefix = format!("{node}:");
    let ports: Vec<&str> = listing
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.strip_prefix(&prefix)
                .is_some_and(|port| port.starts_with("monitor_") == monitor)
        })
        .collect();
    ports
        .iter()
        .find(|p| ["_FL", "_MONO", "_AUX0"].iter().any(|s| p.ends_with(s)))
        .or(ports.first())
        .map(|p| p.to_string())
}

pub fn has_port(listing: &str, port: &str) -> bool {
    listing.lines().any(|l| l.trim() == port)
}

/// Node names of a recording's PipeWire objects.
pub struct Names {
    pub record: String,
    pub aec_capture: String,
    pub aec_source: String,
    pub aec_reference: String,
}

impl Names {
    pub fn new(id: &str) -> Self {
        Self {
            record: format!("meeting-recorder-{id}"),
            aec_capture: format!("meeting-recorder-{id}-aec-capture"),
            aec_source: format!("meeting-recorder-{id}-aec-source"),
            aec_reference: format!("meeting-recorder-{id}-aec-reference"),
        }
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

/// Configuration of a `pipewire -c` client process hosting an echo
/// canceller for the duration of one recording, so the mic is open only
/// while recording. Its reference is a stream on the sink's monitor
/// (`monitor.mode`), so the remote side playing to the ordinary sink is what
/// gets cancelled. Mono, and linked by capture rather than the session
/// manager (`node.autoconnect = false`). Noise suppression is off: it eats
/// steady sounds, and the transcriber copes with noise better than with
/// its artifacts.
pub fn aec_config(names: &Names) -> String {
    format!(
        r#"context.properties = {{
    log.level = 0
}}
context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}}
context.modules = [
    {{ name = libpipewire-module-rt, flags = [ ifexists nofail ] }}
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-echo-cancel
        args = {{
            monitor.mode = true
            audio.channels = 1
            audio.position = [ MONO ]
            aec.args = {{
                webrtc.noise_suppression = false
            }}
            capture.props = {{
                node.name = {capture}
                node.autoconnect = false
            }}
            source.props = {{
                node.name = {source}
                node.description = "Meeting recorder: echo-cancelled mic"
                node.autoconnect = false
            }}
            sink.props = {{
                node.name = {reference}
                node.autoconnect = false
            }}
        }}
    }}
]
"#,
        capture = quote(&names.aec_capture),
        source = quote(&names.aec_source),
        reference = quote(&names.aec_reference),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dump(objects: Value) -> Graph {
        Graph::from_dump(&objects.to_string()).unwrap()
    }

    fn defaults(sink: &str, source: &str) -> Value {
        json!({
            "id": 30,
            "type": "PipeWire:Interface:Metadata",
            "props": { "metadata.name": "default" },
            "metadata": [
                { "subject": 0, "key": "default.configured.audio.sink", "type": "Spa:String:JSON", "value": { "name": "other" } },
                { "subject": 0, "key": "default.audio.sink", "type": "Spa:String:JSON", "value": { "name": sink } },
                { "subject": 0, "key": "default.audio.source", "type": "Spa:String:JSON", "value": { "name": source } },
            ]
        })
    }

    fn node(id: u64, name: &str, device: u64, extra: Value) -> Value {
        let mut props =
            json!({ "node.name": name, "media.class": "Audio/Sink", "device.id": device });
        props
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({ "id": id, "type": "PipeWire:Interface:Node", "info": { "props": props } })
    }

    fn device(id: u64, props: Value, routes: Value) -> Value {
        json!({ "id": id, "type": "PipeWire:Interface:Device",
                "info": { "props": props, "params": { "Route": routes } } })
    }

    #[test]
    fn defaults_come_from_the_default_metadata() {
        let g = dump(json!([defaults("speakers", "mic")]));
        assert_eq!(g.default_sink().unwrap(), "speakers");
        assert_eq!(g.default_source().unwrap(), "mic");

        let old = dump(json!([{
            "id": 30, "type": "PipeWire:Interface:Metadata",
            "props": { "metadata.name": "default" },
            "metadata": [{ "subject": 0, "key": "default.audio.sink", "value": "{\"name\":\"s\"}" }]
        }]));
        assert_eq!(old.default_sink().unwrap(), "s");
        assert!(old.default_source().is_err());
        assert!(dump(json!([])).default_sink().is_err());
    }

    #[test]
    fn headsets_by_form_factor() {
        let g = dump(json!([
            node(50, "bt", 40, json!({})),
            device(
                40,
                json!({ "device.api": "bluez5", "device.form-factor": "headset" }),
                json!([])
            ),
            node(51, "usb", 41, json!({})),
            device(41, json!({ "device.form-factor": "headphone" }), json!([])),
            node(52, "speaker", 42, json!({})),
            device(
                42,
                json!({ "device.api": "bluez5", "device.form-factor": "speaker" }),
                json!([])
            ),
        ]));
        assert!(g.is_headset("bt"));
        assert!(g.is_headset("usb"));
        assert!(!g.is_headset("speaker"));
        assert!(!g.is_headset("missing"));
    }

    #[test]
    fn headphone_jack_by_the_active_route_of_the_nodes_device() {
        let routes = json!([
            { "direction": "Input", "device": 0, "name": "analog-input-headset-mic" },
            { "direction": "Output", "device": 0, "name": "analog-output-headphones", "description": "Headphones" },
            { "direction": "Output", "device": 3, "name": "hdmi-output-0", "description": "HDMI / DisplayPort" },
        ]);
        let g = dump(json!([
            node(50, "analog", 40, json!({ "card.profile.device": 0 })),
            node(51, "hdmi", 40, json!({ "card.profile.device": 3 })),
            device(40, json!({ "device.api": "alsa" }), routes),
        ]));
        assert!(g.is_headset("analog"));
        assert!(!g.is_headset("hdmi"));

        let speakers = dump(json!([
            node(50, "analog", 40, json!({ "card.profile.device": "0" })),
            device(
                40,
                json!({}),
                json!([
                    { "direction": "Output", "device": 0, "name": "analog-output-speaker", "description": "Speakers" }
                ])
            ),
        ]));
        assert!(!speakers.is_headset("analog"));
    }

    #[test]
    fn one_port_per_channel() {
        let listing = "\
alsa_output.pci.analog-stereo:monitor_FL
alsa_output.pci.analog-stereo:monitor_FR
alsa_input.usb.mono:capture_MONO
alsa_input.pci.analog-stereo:capture_FL
alsa_input.pci.analog-stereo:capture_FR
odd:capture_1
odd:capture_2
";
        assert_eq!(
            pick_output_port(listing, "alsa_output.pci.analog-stereo", true).as_deref(),
            Some("alsa_output.pci.analog-stereo:monitor_FL")
        );
        assert_eq!(
            pick_output_port(listing, "alsa_output.pci.analog-stereo", false),
            None
        );
        assert_eq!(
            pick_output_port(listing, "alsa_input.usb.mono", false).as_deref(),
            Some("alsa_input.usb.mono:capture_MONO")
        );
        assert_eq!(
            pick_output_port(listing, "odd", false).as_deref(),
            Some("odd:capture_1")
        );
        // A name that is a prefix of another node's does not match it.
        assert_eq!(pick_output_port(listing, "alsa_input.pci", false), None);
        assert!(has_port(listing, "odd:capture_2"));
        assert!(!has_port(listing, "odd:capture_3"));
    }

    #[test]
    fn aec_config_names_the_recordings_nodes() {
        let config = aec_config(&Names::new("20261222-140512"));
        assert!(config.contains(r#"node.name = "meeting-recorder-20261222-140512-aec-source""#));
        assert!(config.contains("monitor.mode = true"));
        assert_eq!(config.matches("node.autoconnect = false").count(), 3);
    }
}
