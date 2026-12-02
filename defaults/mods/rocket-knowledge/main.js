// Lightweight native GPUI Knowledge Panel: Search, Linked Notes (1-hop & 2-hop neighbors), and Ask.
// Backed directly by the in-process `rocket` Rust HostModule (0 HTTP, 0 WebSockets, 0 ML RAM at idle).
// All SQLite operations execute asynchronously on background WAL threads so the GPUI UI never freezes.

import { View, div } from "gpui-kit";
import { v_flex, h_flex, InputState, Input } from "gpui-base";
import { spaces, panes, focused, hc, theme, openOverlay, window } from "herdr";
import * as rocket from "rocket";

function activeFolder() {
  const space = spaces().find((s) => s.active);
  const f = focused();
  const pane = f?.pane ? panes().find((p) => p.pane === f.pane) : null;
  return pane?.cwd || f?.cwd || space?.folder || null;
}

function activeTerminal() {
  const f = focused();
  return f?.terminal || null;
}

function shortPath(p) {
  if (!p) return "";
  const parts = p.replace(/\\/g, "/").split("/");
  return parts.length > 3 ? `…/${parts.slice(-3).join("/")}` : p;
}

export default class RocketKnowledgePanel extends View {
  init(_props, cx) {
    this.tab = "search"; // "search" | "notes" | "ask"
    this.scope = "linked"; // "project" | "linked" | "all"
    this.project = null;
    this.lastFolder = undefined;
    this.skippedReason = null;
    this.syncing = false;
    this.syncNote = null;
    this.error = null;

    // Async request sequence guards (drop stale responses)
    this.folderSeq = 0;
    this.searchSeq = 0;
    this.notesSeq = 0;
    this.neighborSeq = 0;
    this.docSeq = 0;

    // Search & reader state
    this.searchInput = InputState.new({ placeholder: "Search docs & code (FTS5 / hybrid)…" });
    this.searchQuery = "";
    this.searching = false;
    this.hits = [];
    this.selectedDoc = null;
    this.loadingDoc = false;

    // Linked Notes / 2-Hop state
    this.noteFilterInput = InputState.new({ placeholder: "Filter linked notes…" });
    this.noteFilter = "";
    this.loadingNotes = false;
    this.notes = [];
    this.loadingNeighbors = false;
    this.neighbors = null;

    // Ask state
    this.askInput = InputState.new({ placeholder: "Ask a grounded question…" });
    this.asking = false;
    this.askResult = null;
    this.conversationId = null;

    this.searchInput.on("change", (_e, cx) => {
      this.searchQuery = this.searchInput.value();
      this.runSearch(cx, false);
    });
    this.searchInput.on("submit", (_e, cx) => {
      this.searchQuery = this.searchInput.value();
      this.runSearch(cx, true);
    });

    this.noteFilterInput.on("change", (_e, cx) => {
      this.noteFilter = this.noteFilterInput.value();
      this.refreshNotes(cx, false);
    });
    this.noteFilterInput.on("submit", (_e, cx) => {
      this.noteFilter = this.noteFilterInput.value();
      this.refreshNotes(cx, true);
    });

    this.askInput.on("submit", (_e, cx) => {
      this.runAsk(cx);
    });

    this.checkFolder(cx);
    cx.timer.every(1000, (cx) => {
      if (window()?.active !== false) this.checkFolder(cx);
    });
  }

  checkFolder(cx) {
    const folder = activeFolder();
    if (folder === this.lastFolder) return;
    this.lastFolder = folder;
    const seq = ++this.folderSeq;

    cx.spawn(async (cx) => {
      try {
        if (folder) {
          const res = await rocket.ensureProjectForFolder(folder);
          if (this.folderSeq !== seq) return;
          if (res?.skipped) {
            this.project = null;
            this.skippedReason = res.reason || "Open a project folder to index.";
            this.notes = [];
            this.hits = [];
            this.neighbors = null;
            this.selectedDoc = null;
            this.error = null;
            this.syncNote = null;
            cx.notify();
            return;
          }
          const changed = this.project?.id !== res?.id;
          this.project = res;
          this.skippedReason = null;
          this.error = null;
          if (changed) {
            this.neighbors = null;
            this.selectedDoc = null;
            this.syncNote = null;
            this.hits = [];
            this.notes = [];
          }
          cx.notify();
          if (this.tab === "notes") this.refreshNotes(cx, true);
          if (this.searchQuery.trim()) this.runSearch(cx, true);
        } else if (!this.project) {
          const list = rocket.listProjects();
          if (this.folderSeq !== seq) return;
          if (list.length > 0) {
            this.project = list[0];
            this.skippedReason = null;
            cx.notify();
            if (this.tab === "notes") this.refreshNotes(cx, true);
          }
        }
      } catch (e) {
        if (this.folderSeq !== seq) return;
        this.error = String(e?.message ?? e);
        cx.notify();
      }
    });
  }

  syncNow(cx) {
    if (this.syncing || !this.project) return;
    this.syncing = true;
    this.error = null;
    this.syncNote = "Indexing in background…";
    cx.notify();
    const pid = this.project.id;
    cx.spawn(async (cx) => {
      try {
        const res = await rocket.syncProject(pid);
        if (this.project?.id === pid) {
          this.project = { ...this.project, lastSyncedAt: Date.now() };
        }
        this.syncNote = `Indexed ${res.documentsIndexed} (${res.documentsSkipped} unchanged, ${res.linksResolved} links) in ${res.elapsedMs}ms`;
        this.syncing = false;
        cx.notify();
        if (this.tab === "notes") this.refreshNotes(cx, true);
        if (this.searchQuery.trim()) this.runSearch(cx, true);
      } catch (e) {
        this.error = String(e?.message ?? e);
        this.syncNote = null;
        this.syncing = false;
        cx.notify();
      }
    });
  }

  runSearch(cx, immediate = false) {
    const seq = ++this.searchSeq;
    const q = this.searchQuery.trim();
    if (!this.project || !q) {
      this.hits = [];
      this.searching = false;
      cx.notify();
      return;
    }
    const pid = this.project.id;
    const scope = this.scope;
    this.searching = true;
    cx.notify();
    cx.spawn(async (cx) => {
      if (!immediate) await cx.sleep(120);
      if (this.searchSeq !== seq) return;
      try {
        const hits = await rocket.search(pid, q, scope, 25);
        if (this.searchSeq !== seq) return;
        this.hits = Array.isArray(hits) ? hits : [];
        this.error = null;
      } catch (e) {
        if (this.searchSeq !== seq) return;
        this.error = String(e?.message ?? e);
      } finally {
        if (this.searchSeq === seq) {
          this.searching = false;
          cx.notify();
        }
      }
    });
  }

  refreshNotes(cx, immediate = false) {
    const seq = ++this.notesSeq;
    if (!this.project) {
      this.notes = [];
      this.loadingNotes = false;
      cx.notify();
      return;
    }
    const pid = this.project.id;
    const scope = this.scope;
    const filter = this.noteFilter;
    this.loadingNotes = true;
    cx.notify();
    cx.spawn(async (cx) => {
      if (!immediate) await cx.sleep(120);
      if (this.notesSeq !== seq) return;
      try {
        const notes = await rocket.listNotes(pid, scope, filter, 80);
        if (this.notesSeq !== seq) return;
        this.notes = Array.isArray(notes) ? notes : [];
        this.error = null;
      } catch (e) {
        if (this.notesSeq !== seq) return;
        this.error = String(e?.message ?? e);
      } finally {
        if (this.notesSeq === seq) {
          this.loadingNotes = false;
          cx.notify();
        }
      }
    });
  }

  openNeighbors(docId, cx) {
    const seq = ++this.neighborSeq;
    const scope = this.scope;
    this.tab = "notes";
    this.selectedDoc = null;
    this.loadingNeighbors = true;
    this.error = null;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const res = await rocket.noteNeighbors(docId, scope);
        if (this.neighborSeq !== seq) return;
        this.neighbors = res;
        this.error = null;
      } catch (e) {
        if (this.neighborSeq !== seq) return;
        this.error = String(e?.message ?? e);
      } finally {
        if (this.neighborSeq === seq) {
          this.loadingNeighbors = false;
          cx.notify();
        }
      }
    });
  }

  openDocument(docId, cx) {
    const seq = ++this.docSeq;
    this.tab = "search";
    this.loadingDoc = true;
    this.error = null;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const detail = await rocket.getDocument(docId);
        if (this.docSeq !== seq) return;
        this.selectedDoc = detail;
        this.error = null;
      } catch (e) {
        if (this.docSeq !== seq) return;
        this.error = String(e?.message ?? e);
      } finally {
        if (this.docSeq === seq) {
          this.loadingDoc = false;
          cx.notify();
        }
      }
    });
  }

  sendPathToPane(filePath, cx) {
    const term = activeTerminal();
    if (!term || !filePath) return;
    cx.spawn(async () => {
      try {
        await hc(["send", term, filePath]);
      } catch {}
    });
  }

  runAsk(cx) {
    const q = this.askInput.value().trim();
    if (!q || !this.project || this.asking) return;
    this.asking = true;
    this.error = null;
    cx.notify();
    const pid = this.project.id;
    const scope = this.scope;
    const cid = this.conversationId;
    cx.spawn(async (cx) => {
      try {
        const res = await rocket.ask(pid, q, scope, cid ?? undefined);
        this.askResult = res;
        this.conversationId = res.conversationId;
      } catch (e) {
        this.error = String(e?.message ?? e);
      } finally {
        this.asking = false;
        cx.notify();
      }
    });
  }

  cycleScope(cx) {
    const order = ["linked", "project", "all"];
    this.scope = order[(order.indexOf(this.scope) + 1) % order.length];
    cx.notify();
    if (this.tab === "notes") {
      if (this.neighbors?.note?.id) {
        this.openNeighbors(this.neighbors.note.id, cx);
      } else {
        this.refreshNotes(cx, true);
      }
    }
    if (this.searchQuery.trim()) this.runSearch(cx, true);
  }

  renderTabBtn(id, label, t, cx) {
    const active = this.tab === id;
    return div()
      .id(`rk-tab-${id}`)
      .flex_none()
      .px(8)
      .py(4)
      .rounded(6)
      .cursor_pointer()
      .text_size(12)
      .font_weight(active ? 600 : 400)
      .bg(active ? t.raised : t.background)
      .text_color(active ? t.foreground : t.muted)
      .on_click(() => {
        this.tab = id;
        this.selectedDoc = null;
        cx.notify();
        if (id === "notes" && !this.neighbors) this.refreshNotes(cx, true);
      })
      .child(label);
  }

  renderNeighborRow(item, prefix, t, cx) {
    return v_flex()
      .id(`rk-nb-${prefix}-${item.id}`)
      .flex_none()
      .p(8)
      .gap(2)
      .rounded(6)
      .border_1()
      .border_color(t.border)
      .cursor_pointer()
      .hover((s) => s.bg(t.hover))
      .on_click(() => this.openNeighbors(item.id, cx))
      .child(
        h_flex()
          .items_center()
          .justify_between()
          .gap(6)
          .child(div().flex_1().min_w(0).truncate().text_size(12).font_weight(600).child(item.title))
          .child(div().flex_none().text_size(10.5).text_color(t.accent).child(`Q ${Number(item.qValue).toFixed(2)}`))
      )
      .child(
        div()
          .truncate()
          .text_size(11)
          .text_color(t.dim)
          .child(
            item.viaTitle
              ? `via ${item.viaTitle} · ${shortPath(item.path)}`
              : `${item.linkType} · ${shortPath(item.path)}`
          )
      );
  }

  renderIndexBanner(t, cx) {
    if (this.skippedReason) {
      return v_flex()
        .flex_none()
        .p(10)
        .gap(4)
        .rounded(6)
        .border_1()
        .border_color(t.border)
        .bg(t.raised)
        .child(div().text_size(12).font_weight(600).child("Project folder required"))
        .child(div().text_size(11.5).text_color(t.muted).child(this.skippedReason));
    }
    if (this.project && !this.project.lastSyncedAt && !this.syncing) {
      return h_flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(8)
        .p(8)
        .rounded(6)
        .border_1()
        .border_color(t.border)
        .bg(t.raised)
        .child(
          div()
            .flex_1()
            .min_w(0)
            .text_size(11.5)
            .text_color(t.muted)
            .child(`"${this.project.name}" is not indexed yet.`)
        )
        .child(
          div()
            .id("rk-index-now")
            .flex_none()
            .px(8)
            .py(4)
            .rounded(5)
            .bg(t.accent)
            .text_color(t.accent_foreground)
            .cursor_pointer()
            .text_size(11.5)
            .font_weight(600)
            .on_click(() => this.syncNow(cx))
            .child("Index folder")
        );
    }
    return null;
  }

  renderSearchTab(t, cx) {
    if (this.loadingDoc) {
      return v_flex()
        .flex_1()
        .min_h(0)
        .p(8)
        .child(div().text_size(12).text_color(t.muted).child("Loading document…"));
    }

    if (this.selectedDoc) {
      const d = this.selectedDoc;
      return v_flex()
        .flex_1()
        .min_h(0)
        .gap(8)
        .child(
          h_flex()
            .flex_none()
            .items_center()
            .justify_between()
            .child(
              div()
                .id("rk-doc-back")
                .px(8)
                .py(3)
                .rounded(5)
                .border_1()
                .border_color(t.border)
                .cursor_pointer()
                .text_size(11.5)
                .on_click(() => {
                  this.selectedDoc = null;
                  cx.notify();
                })
                .child("← Back")
            )
            .child(
              h_flex()
                .gap(6)
                .child(
                  div()
                    .id("rk-doc-neighbors")
                    .px(8)
                    .py(3)
                    .rounded(5)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .text_size(11.5)
                    .on_click(() => this.openNeighbors(d.id, cx))
                    .child("Neighbors")
                )
                .child(
                  div()
                    .id("rk-doc-send")
                    .px(8)
                    .py(3)
                    .rounded(5)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .text_size(11.5)
                    .on_click(() => this.sendPathToPane(d.path, cx))
                    .child("Send path")
                )
            )
        )
        .child(div().flex_none().text_size(13.5).font_weight(600).child(d.title))
        .child(div().flex_none().truncate().text_size(11).text_color(t.dim).child(shortPath(d.path)))
        .child(
          v_flex()
            .id("rk-doc-chunks")
            .flex_1()
            .min_h(0)
            .overflow_y_scrollbar()
            .gap(8)
            .pr(4)
            .children(
              (d.chunks ?? []).slice(0, 24).map((ch, idx) =>
                v_flex()
                  .id(`rk-chunk-${ch.id ?? idx}`)
                  .flex_none()
                  .p(8)
                  .gap(4)
                  .rounded(6)
                  .bg(t.raised)
                  .child(div().text_size(11).text_color(t.accent).child(ch.headingPath || "(intro)"))
                  .child(div().text_size(11.5).text_color(t.foreground).child(String(ch.content ?? "").slice(0, 1000)))
              )
            )
        );
    }

    return v_flex()
      .flex_1()
      .min_h(0)
      .gap(8)
      .child(
        div()
          .flex_none()
          .px(8)
          .py(6)
          .rounded(6)
          .border_1()
          .border_color(t.border)
          .bg(t.raised)
          .child(Input.new(this.searchInput).w_full().text_size(12.5).text_color(t.foreground))
      )
      .child(
        v_flex()
          .id("rk-search-hits")
          .flex_1()
          .min_h(0)
          .overflow_y_scrollbar()
          .gap(6)
          .pr(4)
          .children(
            this.searching && this.hits.length === 0
              ? [div().flex_none().text_size(12).text_color(t.muted).child("Searching…")]
              : this.hits.length === 0
              ? [
                  div()
                    .flex_none()
                    .text_size(12)
                    .text_color(t.muted)
                    .child(
                      this.searchQuery.trim()
                        ? "No matching passages."
                        : "Type to search indexed Markdown & code (FTS5 + RRF + 2-hop)."
                    ),
                ]
              : this.hits.map((h, idx) =>
                  v_flex()
                    .id(`rk-hit-${h.documentId}-${idx}`)
                    .flex_none()
                    .p(8)
                    .gap(3)
                    .rounded(6)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .hover((s) => s.bg(t.hover))
                    .on_click(() => this.openDocument(h.documentId, cx))
                    .child(
                      h_flex()
                        .items_center()
                        .justify_between()
                        .gap(6)
                        .child(div().flex_1().min_w(0).truncate().text_size(12).font_weight(600).child(h.documentTitle))
                        .child(
                          div()
                            .flex_none()
                            .text_size(10.5)
                            .text_color(t.accent)
                            .child(h.hop > 0 ? `${h.hop}-hop · Q ${Number(h.qValue).toFixed(2)}` : `Q ${Number(h.qValue).toFixed(2)}`)
                        )
                    )
                    .child(
                      div()
                        .truncate()
                        .text_size(11)
                        .text_color(t.dim)
                        .child(`${h.headingPath || "(intro)"} · ${shortPath(h.documentPath)}`)
                    )
                    .child(div().text_size(11.5).text_color(t.muted).child(String(h.content ?? "").slice(0, 180)))
                )
          )
      );
  }

  renderNotesTab(t, cx) {
    if (this.loadingNeighbors) {
      return v_flex()
        .flex_1()
        .min_h(0)
        .p(8)
        .child(div().text_size(12).text_color(t.muted).child("Loading linked neighbors…"));
    }

    if (this.neighbors) {
      const n = this.neighbors;
      return v_flex()
        .flex_1()
        .min_h(0)
        .gap(8)
        .child(
          h_flex()
            .flex_none()
            .items_center()
            .justify_between()
            .child(
              div()
                .id("rk-notes-back")
                .px(8)
                .py(3)
                .rounded(5)
                .border_1()
                .border_color(t.border)
                .cursor_pointer()
                .text_size(11.5)
                .on_click(() => {
                  this.neighbors = null;
                  cx.notify();
                  if (this.notes.length === 0) this.refreshNotes(cx, true);
                })
                .child("← All notes")
            )
            .child(
              h_flex()
                .gap(6)
                .child(
                  div()
                    .id("rk-note-read")
                    .px(8)
                    .py(3)
                    .rounded(5)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .text_size(11.5)
                    .on_click(() => this.openDocument(n.note.id, cx))
                    .child("Read")
                )
                .child(
                  div()
                    .id("rk-note-send")
                    .px(8)
                    .py(3)
                    .rounded(5)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .text_size(11.5)
                    .on_click(() => this.sendPathToPane(n.note.path, cx))
                    .child("Send path")
                )
            )
        )
        .child(
          v_flex()
            .id("rk-neighbors-scroll")
            .flex_1()
            .min_h(0)
            .overflow_y_scrollbar()
            .gap(8)
            .pr(4)
            .child(
              v_flex()
                .flex_none()
                .p(8)
                .gap(3)
                .rounded(6)
                .bg(t.raised)
                .child(div().text_size(13).font_weight(600).child(n.note.title))
                .child(
                  div()
                    .truncate()
                    .text_size(11)
                    .text_color(t.dim)
                    .child(`${n.note.kind} · Q ${Number(n.note.qValue).toFixed(2)} · ${shortPath(n.note.path)}`)
                )
            )
            .child(div().flex_none().text_size(11).font_weight(600).text_color(t.dim).child(`OUTGOING LINKS (${n.outgoing.length})`))
            .children(
              n.outgoing.length === 0
                ? [div().flex_none().text_size(11.5).text_color(t.muted).child("No outgoing links.")]
                : n.outgoing.map((item) => this.renderNeighborRow(item, "out", t, cx))
            )
            .child(div().flex_none().text_size(11).font_weight(600).text_color(t.dim).child(`BACKLINKS (${n.incoming.length})`))
            .children(
              n.incoming.length === 0
                ? [div().flex_none().text_size(11.5).text_color(t.muted).child("No incoming backlinks.")]
                : n.incoming.map((item) => this.renderNeighborRow(item, "in", t, cx))
            )
            .child(div().flex_none().text_size(11).font_weight(600).text_color(t.dim).child(`2-HOP NEIGHBORS (${n.twoHop.length})`))
            .children(
              n.twoHop.length === 0
                ? [div().flex_none().text_size(11.5).text_color(t.muted).child("No 2-hop neighbors.")]
                : n.twoHop.map((item) => this.renderNeighborRow(item, "2h", t, cx))
            )
        );
    }

    return v_flex()
      .flex_1()
      .min_h(0)
      .gap(8)
      .child(
        div()
          .flex_none()
          .px(8)
          .py(6)
          .rounded(6)
          .border_1()
          .border_color(t.border)
          .bg(t.raised)
          .child(Input.new(this.noteFilterInput).w_full().text_size(12.5).text_color(t.foreground))
      )
      .child(
        v_flex()
          .id("rk-notes-list")
          .flex_1()
          .min_h(0)
          .overflow_y_scrollbar()
          .gap(6)
          .pr(4)
          .children(
            this.loadingNotes && this.notes.length === 0
              ? [div().flex_none().text_size(12).text_color(t.muted).child("Loading linked notes…")]
              : this.notes.length === 0
              ? [
                  div()
                    .flex_none()
                    .text_size(12)
                    .text_color(t.muted)
                    .child(
                      this.skippedReason
                        ? "Open a project folder to browse linked notes."
                        : "No indexed notes yet. Click Sync to index this folder."
                    ),
                ]
              : this.notes.map((note) =>
                  v_flex()
                    .id(`rk-note-${note.id}`)
                    .flex_none()
                    .p(8)
                    .gap(2)
                    .rounded(6)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .hover((s) => s.bg(t.hover))
                    .on_click(() => this.openNeighbors(note.id, cx))
                    .child(
                      h_flex()
                        .items_center()
                        .justify_between()
                        .gap(6)
                        .child(div().flex_1().min_w(0).truncate().text_size(12).font_weight(600).child(note.title))
                        .child(div().flex_none().text_size(10.5).text_color(t.accent).child(`Q ${Number(note.qValue).toFixed(2)}`))
                    )
                    .child(
                      div()
                        .truncate()
                        .text_size(11)
                        .text_color(t.dim)
                        .child(`${note.kind} · ${note.outgoingCount} out · ${note.incomingCount} in · ${shortPath(note.path)}`)
                    )
                )
          )
      );
  }

  renderAskTab(t, cx) {
    return v_flex()
      .flex_1()
      .min_h(0)
      .gap(8)
      .child(
        h_flex()
          .flex_none()
          .gap(6)
          .items_center()
          .child(
            div()
              .flex_1()
              .min_w(0)
              .px(8)
              .py(6)
              .rounded(6)
              .border_1()
              .border_color(t.border)
              .bg(t.raised)
              .child(Input.new(this.askInput).w_full().text_size(12.5).text_color(t.foreground))
          )
          .child(
            div()
              .id("rk-ask-submit")
              .flex_none()
              .px(10)
              .py(6)
              .rounded(6)
              .bg(t.accent)
              .text_color(t.accent_foreground)
              .cursor_pointer()
              .text_size(12)
              .font_weight(600)
              .on_click(() => this.runAsk(cx))
              .child(this.asking ? "…" : "Ask")
          )
      )
      .child(
        v_flex()
          .id("rk-ask-scroll")
          .flex_1()
          .min_h(0)
          .overflow_y_scrollbar()
          .gap(8)
          .pr(4)
          .child(
            this.askResult
              ? v_flex()
                  .flex_none()
                  .p(10)
                  .gap(8)
                  .rounded(8)
                  .border_1()
                  .border_color(t.border)
                  .bg(t.raised)
                  .child(div().text_size(12.5).child(this.askResult.answer))
                  .child(
                    div()
                      .text_size(10.5)
                      .text_color(t.dim)
                      .child(`Backend: ${this.askResult.backendUsed} · ${(this.askResult.citations ?? []).length} citations`)
                  )
                  .children(
                    (this.askResult.citations ?? []).map((c, idx) =>
                      div()
                        .id(`rk-cite-${c.documentId}-${idx}`)
                        .flex_none()
                        .text_size(11)
                        .text_color(t.accent)
                        .cursor_pointer()
                        .on_click(() => this.openDocument(c.documentId, cx))
                        .child(`[${c.index}] ${c.documentTitle} — ${c.headingPath || "(intro)"}`)
                    )
                  )
              : div()
                  .flex_none()
                  .text_size(12)
                  .text_color(t.muted)
                  .child(this.asking ? "Thinking…" : "Ask questions grounded in your indexed project docs and code.")
          )
      );
  }

  render(cx) {
    const t = theme();
    const banner = this.renderIndexBanner(t, cx);

    return v_flex()
      .id("rocket-knowledge")
      .size_full()
      .min_h(0)
      .overflow_hidden()
      .p(10)
      .gap(8)
      .bg(t.background)
      .text_color(t.foreground)
      .child(
        h_flex()
          .flex_none()
          .items_center()
          .justify_between()
          .gap(6)
          .child(
            div()
              .flex_1()
              .min_w(0)
              .truncate()
              .text_size(13)
              .font_weight(600)
              .child(this.project ? this.project.name : "Rocket Knowledge")
          )
          .child(
            h_flex()
              .flex_none()
              .gap(4)
              .child(
                div()
                  .id("rk-scope-btn")
                  .px(7)
                  .py(3)
                  .rounded(5)
                  .border_1()
                  .border_color(t.border)
                  .cursor_pointer()
                  .text_size(11)
                  .on_click(() => this.cycleScope(cx))
                  .child(`scope: ${this.scope}`)
              )
              .child(
                div()
                  .id("rk-sync-btn")
                  .px(7)
                  .py(3)
                  .rounded(5)
                  .border_1()
                  .border_color(t.border)
                  .cursor_pointer()
                  .text_size(11)
                  .on_click(() => this.syncNow(cx))
                  .child(this.syncing ? "Syncing…" : "Sync")
              )
              .child(
                div()
                  .id("rk-db-btn")
                  .px(7)
                  .py(3)
                  .rounded(5)
                  .border_1()
                  .border_color(t.border)
                  .cursor_pointer()
                  .text_size(11)
                  .on_click(() => openOverlay("rocket-storage"))
                  .child("DB")
              )
          )
      )
      .child(
        h_flex()
          .flex_none()
          .gap(4)
          .child(this.renderTabBtn("search", "Search", t, cx))
          .child(this.renderTabBtn("notes", "Linked Notes", t, cx))
          .child(this.renderTabBtn("ask", "Ask", t, cx))
      )
      .when(Boolean(banner), (el) => el.child(banner))
      .when(Boolean(this.error), (el) =>
        el.child(div().flex_none().text_size(11.5).text_color(t.blocked).child(this.error))
      )
      .when(!this.error && Boolean(this.syncNote), (el) =>
        el.child(div().flex_none().text_size(11).text_color(t.dim).child(this.syncNote))
      )
      .child(
        this.tab === "search"
          ? this.renderSearchTab(t, cx)
          : this.tab === "notes"
          ? this.renderNotesTab(t, cx)
          : this.renderAskTab(t, cx)
      );
  }
}
