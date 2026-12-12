"""Read-only inspector for the fake bridge (EXAMINE + BODY.PEEK only; never modifies anything).

  inspect.py summary               per-mailbox message counts (friendly names)
  inspect.py ids                   JSON {friendly mailbox: [Message-IDs]} (all mailboxes incl. Labels/)
  inspect.py check expected.json   where each expected inbox mail is now + accuracy

Connection settings come from FAKE_BRIDGE_HOST/PORT/USER/PASSWORD (defaults = the fake bridge).
Run with: python3 -I inspect.py ...
NOTE: named inspect.py as requested; run with -I (or from another cwd) so it can't shadow stdlib `inspect`.
"""
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from imaputil import connect, list_mailboxes, quote  # noqa: E402

MID_RE = re.compile(rb"(?im)^message-id:[ \t]*(\S+)")


def selectable(attrs):
    return "\\Noselect" not in attrs and "\\NonExistent" not in attrs


def mailbox_ids(m, raw):
    """Message-IDs in a mailbox, in UID order (EXAMINE = read-only, BODY.PEEK = no \\Seen change)."""
    typ, d = m.select(quote(raw), readonly=True)
    if typ != "OK":
        return None
    n = int(d[0])
    ids = []
    if n:
        typ, data = m.fetch("1:*", "(BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])")
        for item in data:
            if isinstance(item, tuple):
                mo = MID_RE.search(item[1])
                ids.append(mo.group(1).decode() if mo else "<no-message-id>")
    m.close()
    return ids


def snapshot(m):
    snap = {}
    for raw, friendly, attrs in list_mailboxes(m):
        if not selectable(attrs):
            continue
        ids = mailbox_ids(m, raw)
        if ids is not None:
            snap[friendly] = ids
    return snap


def friendly_folder(name):
    return name[len("Folders/"):] if name.startswith("Folders/") else name


def cmd_summary(m):
    snap = snapshot(m)
    w = max(len(k) for k in snap)
    for k in sorted(snap, key=lambda s: (s != "INBOX", s.startswith("Labels/"), s)):
        print(f"{k:<{w}}  {len(snap[k]):>4}")
    nonlabel = {i for k, v in snap.items() if not k.startswith("Labels/") for i in v}
    print(f"-- unique Message-IDs in non-Label mailboxes: {len(nonlabel)}")


def cmd_ids(m):
    print(json.dumps(snapshot(m), indent=1, ensure_ascii=False, sort_keys=True))


def cmd_check(m, path):
    exp = json.load(open(path, encoding="utf-8"))
    snap = snapshot(m)
    where, labels = {}, {}
    for box, ids in snap.items():
        for i in ids:
            if box.startswith("Labels/"):
                labels.setdefault(i, set()).add(box[len("Labels/"):])
            elif box not in ("All Mail", "Starred"):  # virtual views in real Bridge
                where.setdefault(i, []).append(box)
    rows, mistakes = [], []
    for mid, e in exp.items():
        locs = where.get(mid, [])
        non_inbox = [l for l in locs if l != "INBOX"]
        if not locs:
            actual_folder, state = "MISSING", "missing"
        elif non_inbox:
            actual_folder, state = friendly_folder(non_inbox[0]), "moved"
            if len(non_inbox) > 1:
                state = "multiple"
        else:
            actual_folder, state = None, "inbox"
        want_f = e["folder"]
        actual_labels = sorted(labels.get(mid, set()))
        want_l = sorted(e["labels"])
        rows.append(dict(mid=mid, ai=bool(e.get("ai_only")), want_f=want_f, got_f=actual_folder, state=state,
                         want_l=want_l, got_l=actual_labels, subject=e.get("subject", "")))
    def stats(rs):
        n = len(rs)
        if not n:
            return None
        ok = sum(r["got_f"] == r["want_f"] for r in rs)
        tp = sum(len(set(r["want_l"]) & set(r["got_l"])) for r in rs)
        npred = sum(len(r["got_l"]) for r in rs)
        nwant = sum(len(r["want_l"]) for r in rs)
        return dict(n=n, folder_ok=ok, tp=tp, pred=npred, want=nwant)
    def pct(a, b):
        return "n/a" if b == 0 else f"{100.0 * a / b:.1f}%"
    def show(title, rs):
        s = stats(rs)
        if not s:
            print(f"{title}: no emails")
            return
        print(f"{title} (n={s['n']}): folder correct {s['folder_ok']}/{s['n']} = {pct(s['folder_ok'], s['n'])}; "
              f"label precision {s['tp']}/{s['pred']} = {pct(s['tp'], s['pred'])}, "
              f"recall {s['tp']}/{s['want']} = {pct(s['tp'], s['want'])}")
    print("== mistakes ==")
    bad = [r for r in rows if r["got_f"] != r["want_f"] or r["want_l"] != r["got_l"]]
    for r in bad:
        parts = []
        if r["got_f"] != r["want_f"]:
            parts.append(f"folder: want {r['want_f']!r} got {r['got_f']!r} [{r['state']}]")
        if r["want_l"] != r["got_l"]:
            parts.append(f"labels: want {r['want_l']} got {r['got_l']}")
        print(f"  {r['mid']} {'(ai_only) ' if r['ai'] else ''}{r['subject'][:48]!r}: " + "; ".join(parts))
    print(f"  ({len(bad)} of {len(rows)} emails differ from expected)")
    print("== accuracy ==")
    show("all emails", rows)
    show("non-null folder expectations", [r for r in rows if r["want_f"] is not None])
    show("expected to stay in inbox (folder null)", [r for r in rows if r["want_f"] is None])
    show("excluding ai_only", [r for r in rows if not r["ai"]])
    miss = [r["mid"] for r in rows if r["state"] == "missing"]
    print(f"missing from every mailbox: {len(miss)} {miss}")


def main():
    if len(sys.argv) < 2 or sys.argv[1] not in ("summary", "ids", "check"):
        sys.exit("usage: inspect.py summary | ids | check expected.json")
    m = connect()
    try:
        if sys.argv[1] == "summary":
            cmd_summary(m)
        elif sys.argv[1] == "ids":
            cmd_ids(m)
        else:
            if len(sys.argv) < 3:
                sys.exit("usage: inspect.py check expected.json")
            cmd_check(m, sys.argv[2])
    finally:
        try:
            m.logout()
        except Exception:
            pass


main()
