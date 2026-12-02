// Native GPUI Storage & Data Folder dialog backed by the in-process `rocket` Rust HostModule.

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { theme, closeOverlay } from "herdr";
import * as rocket from "rocket";

function fmtBytes(n) {
  const bytes = Number(n) || 0;
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export default class RocketStoragePanel extends View {
  init(_props, cx) {
    this.status = null;
    this.stats = null;
    this.projects = [];
    this.message = null;
    this.error = null;
    this.busy = false;
    this.handle = cx.focus_handle();
    this.handle.focus();
    this.refresh();
  }

  refresh() {
    try {
      this.status = rocket.status();
      if (this.status?.ready) {
        this.stats = rocket.storageStats();
        this.projects = rocket.listProjects();
      }
      this.error = null;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
  }

  changeFolder(cx) {
    if (this.busy) return;
    this.busy = true;
    this.message = null;
    this.error = null;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const picked = await rocket.pickFolder("Choose Rocket data folder");
        if (picked) {
          rocket.setDataDir(picked, this.status?.retrievalMode ?? "fts_only");
          this.refresh();
          this.message = `Data folder updated to ${picked}`;
        }
      } catch (e) {
        this.error = String(e?.message ?? e);
      } finally {
        this.busy = false;
        cx.notify();
      }
    });
  }

  setMode(mode, cx) {
    if (this.busy || !this.status?.dataDir) return;
    try {
      rocket.setDataDir(this.status.dataDir, mode);
      this.refresh();
      this.message = `Retrieval mode set to ${mode}.`;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
    cx.notify();
  }

  compact(cx) {
    if (this.busy) return;
    try {
      const res = rocket.compactStorage();
      this.refresh();
      this.message = `Compacted DB (reclaimed ${fmtBytes(res.reclaimedBytes)}, now ${fmtBytes(res.afterBytes)}).`;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
    cx.notify();
  }

  render(_cx) {
    const t = theme();
    const s = this.status;
    const st = this.stats;

    return v_flex()
      .p(18)
      .gap(14)
      .bg(t.background)
      .text_color(t.foreground)
      .child(
        h_flex()
          .items_center()
          .justify_between()
          .child(
            div()
              .text_size(16)
              .font_weight(600)
              .child("Rocket ADE — Local Storage")
          )
          .child(
            div()
              .px(10)
              .py(4)
              .rounded(6)
              .border_1()
              .border_color(t.border)
              .cursor_pointer()
              .text_size(12)
              .on_click(() => closeOverlay())
              .child("Close")
          )
      )
      .child(
        v_flex()
          .p(12)
          .gap(6)
          .rounded(8)
          .border_1()
          .border_color(t.border)
          .bg(t.raised)
          .child(div().text_size(11).text_color(t.dim).child("DATA DIRECTORY"))
          .child(div().text_size(12.5).child(s?.dataDir ?? "(not initialized)"))
          .child(
            div()
              .text_size(11.5)
              .text_color(t.muted)
              .child(
                `Mode: ${s?.retrievalMode ?? "fts_only"} · Source: ${s?.source ?? "—"} · SQLite cache cap: 8 MB`
              )
          )
          .child(
            h_flex()
              .gap(6)
              .pt(4)
              .children(
                [
                  ["fts_only", "Ultra-light (FTS5)"],
                  ["hybrid_light", "Hybrid Light"],
                  ["hybrid_accurate", "Hybrid Accurate"],
                ].map(([id, label]) => {
                  const active = (s?.retrievalMode ?? "fts_only") === id;
                  return div()
                    .px(9)
                    .py(4)
                    .rounded(6)
                    .border_1()
                    .border_color(active ? t.accent : t.border)
                    .bg(active ? t.background : t.raised)
                    .text_color(active ? t.foreground : t.muted)
                    .cursor_pointer()
                    .text_size(11.5)
                    .on_click((_ev, cx) => this.setMode(id, cx))
                    .child(label);
                })
              )
          )
          .child(
            h_flex()
              .gap(8)
              .pt(4)
              .child(
                div()
                  .px(12)
                  .py(6)
                  .rounded(6)
                  .border_1()
                  .border_color(t.border)
                  .cursor_pointer()
                  .text_size(12)
                  .on_click((_ev, cx) => this.changeFolder(cx))
                  .child(this.busy ? "Choosing…" : "Change folder…")
              )
              .child(
                div()
                  .px(12)
                  .py(6)
                  .rounded(6)
                  .border_1()
                  .border_color(t.border)
                  .cursor_pointer()
                  .text_size(12)
                  .on_click((_ev, cx) => this.compact(cx))
                  .child("Compact DB (VACUUM)")
              )
          )
      )
      .child(
        h_flex()
          .gap(10)
          .child(
            v_flex()
              .flex_1()
              .p(10)
              .rounded(8)
              .border_1()
              .border_color(t.border)
              .child(div().text_size(11).text_color(t.dim).child("DATABASE"))
              .child(div().text_size(15).font_weight(600).child(fmtBytes((st?.dbBytes ?? 0) + (st?.walBytes ?? 0))))
              .child(div().text_size(11).text_color(t.muted).child(`WAL ${fmtBytes(st?.walBytes ?? 0)}`))
          )
          .child(
            v_flex()
              .flex_1()
              .p(10)
              .rounded(8)
              .border_1()
              .border_color(t.border)
              .child(div().text_size(11).text_color(t.dim).child("MODELS"))
              .child(div().text_size(15).font_weight(600).child(fmtBytes(st?.modelsBytes ?? 0)))
              .child(div().text_size(11).text_color(t.muted).child("On-demand worker"))
          )
          .child(
            v_flex()
              .flex_1()
              .p(10)
              .rounded(8)
              .border_1()
              .border_color(t.border)
              .child(div().text_size(11).text_color(t.dim).child("INDEX"))
              .child(div().text_size(15).font_weight(600).child(`${s?.projectCount ?? 0} projects`))
              .child(div().text_size(11).text_color(t.muted).child(`${s?.documentCount ?? 0} docs · ${s?.chunkCount ?? 0} chunks`))
          )
      )
      .child(
        this.error
          ? div().text_size(12).text_color(t.blocked).child(this.error)
          : this.message
          ? div().text_size(12).text_color(t.accent).child(this.message)
          : div().text_size(11.5).text_color(t.dim).child("Tip: Open via Command Palette -> Rocket: Storage & Data Folder")
      );
  }
}
