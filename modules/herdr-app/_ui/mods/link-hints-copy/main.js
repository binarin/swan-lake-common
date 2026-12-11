// link-hints-copy: Ctrl+Shift+Y's way into link-hints, to copy a link's target
// instead of opening it. keys.json's mod.open passes no props, so this opens
// link-hints with props.action "copy" (as its mod.json overlay) and closes itself.
import { View, div } from "gpui-kit";
import { closeOverlay, openOverlay, props } from "herdr";

export default class LinkHintsCopy extends View {
  init() {
    closeOverlay(props().overlay);
    openOverlay({ mod: "link-hints", kind: "popup", at: "top", offset: 0, width: 2, height: 2, frame: "none", props: { action: "copy" } });
  }

  render() {
    return div();
  }
}
