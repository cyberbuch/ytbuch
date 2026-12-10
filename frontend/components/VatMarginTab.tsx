"use client";

// Режим на маржа (чл.143-151 ЗДДС): преглед по стока, месечен протокол чл.90
// ППЗДДС и корекции от предходни периоди. „Всичко или нищо“ — блоковете спират
// създаването; при променени продажби протоколът се трие и създава наново.

import { useCallback, useEffect, useState } from "react";
import { api, API_BASE, downloadFile, getToken } from "../lib/api";
import { useI18n } from "./I18nProvider";

interface Row {
  product_id: number;
  name: string;
  kind: string;
  purchase_price: string;
  purchase_source: string;
  sale_price: string;
  quantity: string;
  margin: string;
  base: string;
  vat: string;
  deliveries_base: string;
  deliveries_vat: string;
  corrections_base: string;
  corrections_vat: string;
  in_month: boolean;
}

interface Protocol {
  id: number;
  kind: string;
  status: string;
  journal_entry_id: number;
  total_vat: string;
  data: { number?: string; base20?: string; vat20?: string; base0?: string };
}

interface Preview {
  month: string;
  rows: Row[];
  blocks: string[];
  notes: string[];
  protocols: Protocol[];
  unissued_117: number;
  stale: boolean;
}

interface AttachedFile {
  id: number;
  name: string;
  mime: string;
  size: number;
}

function ProtocolFiles({ entryId }: { entryId: number }) {
  const { t } = useI18n();
  const [files, setFiles] = useState<AttachedFile[]>([]);

  useEffect(() => {
    if (entryId <= 0) return;
    let alive = true;
    void api
      .get<{ items: AttachedFile[] }>(`/v1/journal/${entryId}/files`)
      .then((r) => {
        if (alive) setFiles(r.items);
      })
      .catch(() => {
        if (alive) setFiles([]);
      });
    return () => {
      alive = false;
    };
  }, [entryId]);

  if (files.length === 0) return null;
  return (
    <span>
      {" · "}{t("vat.margin.files")}:{" "}
      {files.map((f) => (
        <button
          key={f.id}
          type="button"
          className="btn btn-sm"
          style={{ marginLeft: 4 }}
          onClick={() => void downloadFile(`/v1/journal/${entryId}/files/${f.id}`, f.name)}
        >
          {f.name}
        </button>
      ))}
    </span>
  );
}

function money(raw: string | undefined): string {
  const n = Number(String(raw ?? "").replace(",", "."));
  if (!Number.isFinite(n)) return raw || "0";
  return n.toLocaleString("bg-BG", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

function currentMonth(): string {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}`;
}

export function VatMarginTab() {
  const { t } = useI18n();
  const [month, setMonth] = useState(currentMonth());
  const [pv, setPv] = useState<Preview | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async (m: string) => {
    setError("");
    try {
      const p = await api.get<Preview>(`/v1/vat/margin?month=${m}`);
      setPv(p);
    } catch (e) {
      setPv(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load(month);
  }, [month, load]);

  const create = async () => {
    setBusy(true);
    setError("");
    try {
      await api.post("/v1/vat/margin", { month });
      await load(month);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!window.confirm(t("common.confirmDelete"))) return;
    setBusy(true);
    setError("");
    try {
      await api.del(`/v1/vat/margin?month=${month}`);
      await load(month);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const openPdf = async (doc: string, kind: string) => {
    setError("");
    try {
      const res = await fetch(`${API_BASE}/v1/vat/margin/print?month=${month}&doc=${doc}&kind=${kind}`, { headers: { Authorization: `Bearer ${getToken()}` } });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      window.open(url, "_blank");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const deliveries = pv?.protocols.find((p) => p.kind === "deliveries");
  const corrections = pv?.protocols.find((p) => p.kind === "corrections");

  return (
    <div>
      <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap", marginBottom: 12 }}>
        <input className="input" type="month" style={{ maxWidth: 180 }} value={month} onChange={(e) => setMonth(e.target.value)} />
        <button className="btn btn-primary" disabled={busy || !pv || pv.blocks.length > 0 || pv.protocols.length > 0 || pv.unissued_117 > 0} onClick={() => void create()}>
          {t("vat.margin.create")}
        </button>
        <button className="btn btn-danger" disabled={busy || !pv || pv.protocols.length === 0} onClick={() => void remove()}>
          {t("vat.margin.delete")}
        </button>
      </div>
      {error && <div className="error-text">{error}</div>}
      {pv && pv.unissued_117 > 0 && (
        <div className="error-text">{t("vat.margin.unissued117")}: {pv.unissued_117}</div>
      )}
      {pv && pv.stale && <div className="error-text">{t("vat.margin.stale")}</div>}
      {pv && pv.blocks.length > 0 && (
        <div className="error-text">
          {pv.blocks.map((b, i) => (
            <div key={i}>{b}</div>
          ))}
        </div>
      )}
      {pv && pv.notes.length > 0 && (
        <div className="muted">
          {pv.notes.map((n, i) => (
            <div key={i}>{n}</div>
          ))}
        </div>
      )}
      {pv && (
        <div className="card" style={{ marginTop: 12 }}>
          <div className="content table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>{t("vat.margin.goods")}</th>
                  <th className="num">{t("vat.margin.purchase")}</th>
                  <th className="num">{t("vat.margin.sale")}</th>
                  <th className="num">{t("vat.margin.margin")}</th>
                  <th className="num">{t("vat.margin.base")}</th>
                  <th className="num">{t("vat.margin.vat")}</th>
                  <th>{t("vat.margin.rate")}</th>
                </tr>
              </thead>
              <tbody>
                {pv.rows.length === 0 && (
                  <tr>
                    <td colSpan={7} className="muted">{t("common.empty")}</td>
                  </tr>
                )}
                {pv.rows.map((r) => (
                  <tr key={r.product_id}>
                    <td>
                      {r.name}
                      {r.purchase_source === "начално салдо" ? ` (${t("vat.margin.opening")})` : ""}
                    </td>
                    <td className="num">{money(r.purchase_price)}</td>
                    <td className="num">{money(r.sale_price)}</td>
                    <td className="num">{money(r.margin)}</td>
                    <td className="num">{money(r.base)}</td>
                    <td className="num">{money(r.vat)}</td>
                    <td>{r.kind === "sale_export" ? "0% (чл.146)" : "20%"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
      {pv && pv.protocols.length > 0 && (
        <div className="card content" style={{ marginTop: 12 }}>
          {deliveries && (
            <p>
              <strong>{t("vat.margin.deliveries")}</strong> {deliveries.data.number} · {t("vat.margin.vat")}: {money(deliveries.total_vat)}
              {" · "}{t("vat.margin.base")}: {money(deliveries.data.base20)} / {money(deliveries.data.base0)} (0%)
              {" "}<button type="button" className="btn btn-sm" onClick={() => void openPdf("protocol", "deliveries")}>{t("vat.margin.pdf")}</button>
              {" "}<button type="button" className="btn btn-sm" onClick={() => void openPdf("report", "deliveries")}>{t("vat.margin.report")}</button>
              <ProtocolFiles entryId={deliveries.journal_entry_id} />
            </p>
          )}
          {corrections && (
            <p>
              <strong>{t("vat.margin.corrections")}</strong> {corrections.data.number} · {t("vat.margin.vat")}: {money(corrections.total_vat)}
              {" "}<button type="button" className="btn btn-sm" onClick={() => void openPdf("protocol", "corrections")}>{t("vat.margin.pdf")}</button>
              <ProtocolFiles entryId={corrections.journal_entry_id} />
            </p>
          )}
        </div>
      )}
    </div>
  );
}