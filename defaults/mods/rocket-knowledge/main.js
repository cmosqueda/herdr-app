// Lightweight native GPUI Knowledge Panel: Search, Linked Notes (1-hop & 2-hop neighbors), and Ask.
// Backed directly by the in-process `rocket` Rust HostModule (0 HTTP, 0 WebSockets, 0 ML RAM at idle).

import { View, div } from "gpui-kit";
import { v_flex, h_flex, InputState, Input, Scrollbar } from "gpui-base";
import { spaces, panes, focused, hc, theme, openOverlay } from "herdr";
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
    this.lastFolder = null;
    this.syncing = false;
    this.syncNote = null;
    this.error = null;

    // Search state
    this.searchInput = InputState.new({ placeholder: "Search docs & code (FTS5 / hybrid)…" });
    this.searchQuery = "";
    this.hits = [];
    this.selectedDoc = null;

    // Linked Notes / 2-Hop state
    this.noteFilterInput = InputState.new({ placeholder: "Filter linked notes…" });
    this.noteFilter = "";
    this.notes = [];
    this.neighbors = null;

    // Ask state
    this.askInput = InputState.new({ placeholder: "Ask a grounded question…" });
    this.asking = false;
    this.askResult = null;
    this.conversationId = null;

    this.searchInput.on("change", (_e, cx) => {
      this.searchQuery = this.searchInput.value();
      this.runSearch();
      cx.notify();
    });
    this.searchInput.on("submit", (_e, cx) => {
      this.searchQuery = this.searchInput.value();
      this.runSearch();
      cx.notify();
    });

    this.noteFilterInput.on("change", (_e, cx) => {
      this.noteFilter = this.noteFilterInput.value();
      this.refreshNotes();
      cx.notify();
    });

    this.askInput.on("submit", (_e, cx) => {
      this.runAsk(cx);
    });

    this.ensureActiveProject(cx);
  }

  ensureActiveProject(cx) {
    try {
      const folder = activeFolder();
      if (this.project && (!folder || folder === this.lastFolder)) return;
      const st = rocket.status();
      if (!st?.ready) return;
      if (folder && folder !== this.lastFolder) {
        this.lastFolder = folder;
        this.project = rocket.ensureProjectForFolder(folder);
        this.refreshNotes();
        if (this.searchQuery) this.runSearch();
        if (!this.project?.lastSyncedAt) {
          this.syncNow(cx);
        }
      } else if (!this.project) {
        const list = rocket.listProjects();
        if (list.length > 0) {
          this.project = list[0];
          this.refreshNotes();
        }
      }
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
  }

  syncNow(cx) {
    if (this.syncing || !this.project) return;
    this.syncing = true;
    this.error = null;
    this.syncNote = "Indexing…";
    cx.notify();
    const pid = this.project.id;
    cx.spawn(async (cx) => {
      try {
        const res = await rocket.syncProject(pid);
        this.syncNote = `Indexed ${res.documentsIndexed} (${res.documentsSkipped} unchanged, ${res.linksResolved} links) in ${res.elapsedMs}ms`;
        this.refreshNotes();
        if (this.searchQuery) this.runSearch();
      } catch (e) {
        this.error = String(e?.message ?? e);
        this.syncNote = null;
      } finally {
        this.syncing = false;
        cx.notify();
      }
    });
  }

  runSearch() {
    if (!this.project || !this.searchQuery.trim()) {
      this.hits = [];
      return;
    }
    try {
      this.hits = rocket.search(this.project.id, this.searchQuery, this.scope, 20);
      this.error = null;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
  }

  refreshNotes() {
    if (!this.project) {
      this.notes = [];
      return;
    }
    try {
      this.notes = rocket.listNotes(this.project.id, this.scope, this.noteFilter, 60);
      this.error = null;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
  }

  openNeighbors(docId, cx) {
    try {
      this.neighbors = rocket.noteNeighbors(docId, this.scope);
      this.selectedDoc = null;
      this.tab = "notes";
      this.error = null;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
    cx.notify();
  }

  openDocument(docId, cx) {
    try {
      this.selectedDoc = rocket.getDocument(docId);
      this.error = null;
    } catch (e) {
      this.error = String(e?.message ?? e);
    }
    cx.notify();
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
    this.refreshNotes();
    if (this.searchQuery) this.runSearch();
    if (this.neighbors?.note?.id) {
      this.neighbors = rocket.noteNeighbors(this.neighbors.note.id, this.scope);
    }
    cx.notify();
  }

  renderTabBtn(id, label, t, cx) {
    const active = this.tab === id;
    return div()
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
        if (id === "notes") this.refreshNotes();
        cx.notify();
      })
      .child(label);
  }

  renderNeighborRow(item, t, cx) {
    return v_flex()
      .p(8)
      .gap(2)
      .rounded(6)
      .border_1()
      .border_color(t.border)
      .cursor_pointer()
      .on_click(() => this.openNeighbors(item.id, cx))
      .child(
        h_flex()
          .items_center()
          .justify_between()
          .gap(6)
          .child(div().text_size(12).font_weight(600).child(item.title))
          .child(div().text_size(10.5).text_color(t.accent).child(`Q ${Number(item.qValue).toFixed(2)}`))
      )
      .child(
        div()
          .text_size(11)
          .text_color(t.dim)
          .child(
            item.viaTitle
              ? `via ${item.viaTitle} · ${shortPath(item.path)}`
              : `${item.linkType} · ${shortPath(item.path)}`
          )
      );
  }

  renderSearchTab(t, cx) {
    if (this.selectedDoc) {
      const d = this.selectedDoc;
      return v_flex()
        .flex_1()
        .min_h(0)
        .gap(8)
        .child(
          h_flex()
            .items_center()
            .justify_between()
            .child(
              div()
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
        .child(div().text_size(13.5).font_weight(600).child(d.title))
        .child(div().text_size(11).text_color(t.dim).child(shortPath(d.path)))
        .child(
          v_flex()
            .flex_1()
            .gap(8)
            .children(
              (d.chunks ?? []).slice(0, 12).map((ch) =>
                v_flex()
                  .p(8)
                  .gap(4)
                  .rounded(6)
                  .bg(t.raised)
                  .child(div().text_size(11).text_color(t.accent).child(ch.headingPath || "(intro)"))
                  .child(div().text_size(11.5).text_color(t.foreground).child(ch.content.slice(0, 800)))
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
          .flex_1()
          .gap(6)
          .children(
            this.hits.length === 0
              ? [
                  div()
                    .text_size(12)
                    .text_color(t.muted)
                    .child(
                      this.searchQuery.trim()
                        ? "No matching passages."
                        : "Type to search indexed Markdown & code (FTS5 + RRF + 2-hop)."
                    ),
                ]
              : this.hits.map((h) =>
                  v_flex()
                    .p(8)
                    .gap(3)
                    .rounded(6)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .on_click(() => this.openDocument(h.documentId, cx))
                    .child(
                      h_flex()
                        .items_center()
                        .justify_between()
                        .gap(6)
                        .child(div().text_size(12).font_weight(600).child(h.documentTitle))
                        .child(
                          div()
                            .text_size(10.5)
                            .text_color(t.accent)
                            .child(h.hop > 0 ? `${h.hop}-hop · Q ${Number(h.qValue).toFixed(2)}` : `Q ${Number(h.qValue).toFixed(2)}`)
                        )
                    )
                    .child(div().text_size(11).text_color(t.dim).child(`${h.headingPath || "(intro)"} · ${shortPath(h.documentPath)}`))
                    .child(div().text_size(11.5).text_color(t.muted).child(String(h.content ?? "").slice(0, 180)))
                )
          )
      );
  }

  renderNotesTab(t, cx) {
    if (this.neighbors) {
      const n = this.neighbors;
      return v_flex()
        .flex_1()
        .min_h(0)
        .gap(8)
        .child(
          h_flex()
            .items_center()
            .justify_between()
            .child(
              div()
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
                })
                .child("← All notes")
            )
            .child(
              h_flex()
                .gap(6)
                .child(
                  div()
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
            .p(8)
            .gap(3)
            .rounded(6)
            .bg(t.raised)
            .child(div().text_size(13).font_weight(600).child(n.note.title))
            .child(div().text_size(11).text_color(t.dim).child(`${n.note.kind} · Q ${Number(n.note.qValue).toFixed(2)} · ${shortPath(n.note.path)}`))
        )
        .child(div().text_size(11).font_weight(600).text_color(t.dim).child(`OUTGOING LINKS (${n.outgoing.length})`))
        .children(
          n.outgoing.length === 0
            ? [div().text_size(11.5).text_color(t.muted).child("No outgoing links.")]
            : n.outgoing.map((item) => this.renderNeighborRow(item, t, cx))
        )
        .child(div().text_size(11).font_weight(600).text_color(t.dim).child(`BACKLINKS (${n.incoming.length})`))
        .children(
          n.incoming.length === 0
            ? [div().text_size(11.5).text_color(t.muted).child("No incoming backlinks.")]
            : n.incoming.map((item) => this.renderNeighborRow(item, t, cx))
        )
        .child(div().text_size(11).font_weight(600).text_color(t.dim).child(`2-HOP NEIGHBORS (${n.twoHop.length})`))
        .children(
          n.twoHop.length === 0
            ? [div().text_size(11.5).text_color(t.muted).child("No 2-hop neighbors.")]
            : n.twoHop.map((item) => this.renderNeighborRow(item, t, cx))
        );
    }

    return v_flex()
      .flex_1()
      .min_h(0)
      .gap(8)
      .child(
        div()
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
          .flex_1()
          .gap(6)
          .children(
            this.notes.length === 0
              ? [div().text_size(12).text_color(t.muted).child("No indexed notes yet. Click Sync to index this folder.")]
              : this.notes.slice(0, 40).map((note) =>
                  v_flex()
                    .p(8)
                    .gap(2)
                    .rounded(6)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .on_click(() => this.openNeighbors(note.id, cx))
                    .child(
                      h_flex()
                        .items_center()
                        .justify_between()
                        .gap(6)
                        .child(div().text_size(12).font_weight(600).child(note.title))
                        .child(div().text_size(10.5).text_color(t.accent).child(`Q ${Number(note.qValue).toFixed(2)}`))
                    )
                    .child(
                      div()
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
          .gap(6)
          .items_center()
          .child(
            div()
              .flex_1()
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
        this.askResult
          ? v_flex()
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
                (this.askResult.citations ?? []).map((c) =>
                  div()
                    .text_size(11)
                    .text_color(t.accent)
                    .cursor_pointer()
                    .on_click(() => this.openDocument(c.documentId, cx))
                    .child(`[${c.index}] ${c.documentTitle} — ${c.headingPath || "(intro)"}`)
                )
              )
          : div()
              .text_size(12)
              .text_color(t.muted)
              .child("Ask questions grounded in your indexed project docs and code.")
      );
  }

  render(cx) {
    this.ensureActiveProject(cx);
    const t = theme();

    return v_flex()
      .size_full()
      .p(10)
      .gap(10)
      .bg(t.background)
      .text_color(t.foreground)
      .child(
        h_flex()
          .items_center()
          .justify_between()
          .gap(6)
          .child(
            div()
              .text_size(13)
              .font_weight(600)
              .child(this.project ? this.project.name : "Rocket Knowledge")
          )
          .child(
            h_flex()
              .gap(4)
              .child(
                div()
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
          .gap(4)
          .child(this.renderTabBtn("search", "Search", t, cx))
          .child(this.renderTabBtn("notes", "Linked Notes", t, cx))
          .child(this.renderTabBtn("ask", "Ask", t, cx))
      )
      .child(
        this.error
          ? div().text_size(11.5).text_color(t.blocked).child(this.error)
          : this.syncNote
          ? div().text_size(11).text_color(t.dim).child(this.syncNote)
          : div()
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
