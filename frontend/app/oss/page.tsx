"use client";

// OSS отчети (режим „В Съюза“, чл.156 ЗДДС): чернова → преглед → създаване.
// Редовете пазят оригиналната валута и еврото; контировката е Дт 411 / Кт 70x /
// Кт 4534. Декларирането в дневника и тримесечната справка са отделни стъпки.

import { useCallback, useEffect, useState } from "react";
import { RequireAuth } from "../../components/RequireAuth";
import { useI18n } from "../../components/I18nProvider";
import { api, downloadFile, ACTIVE_COMPANY_EVENT } from "../../lib/api";
import { OssReturnPanel } from "../../components/OssReturnPanel";

interface Status {
  enabled: boolean;
  counterpart_id: number;
  missing: string[];
}

interface Country {
  code: string;
  name: string;
  currency: string;
  standard: string;
  reduced: string;
  goods_only: boolean;
}

interface Report {
  id: number;
  number: string;
  report_date: string;
  vat_period: string;
  status: string;
  counterpart_id: number;
  correction_of: number;
  correction_number: string;
  correction_date: string;
  correction_period: string;
  total_base: string;
  total_vat: string;
  total_gross: string;
  lines_count?: number;
}

interface Line {
  account_number: string;
  country: string;
  supply_kind: string;
  rate_kind: string;
  rate: string;
  gross: string;
  currency: string;
  delivery_date: string;
  fx_rate: string;
  quantity: string;
  order_no: string;
  description: string;
  base_eur?: string;
  vat_eur?: string;
  gross_eur?: string;
}

interface Group {
  country: string;
  country_name: string;
  supply_kind: string;
  rate_kind: string;
  rate: string;
  count: number;
  base_eur: string;
  vat_eur: string;
  gross_eur: string;
}

interface Declaration {
  month: string;
  enabled: boolean;
  expected_base: string;
  drafts: number;
  declaration: { id: number; number: string; journal_entry_id: number; total_base: string } | null;
  declared_base: string;
  matches: boolean;
}

interface Preview {
  errors: { line: number; message: string }[];
  summary: {
    groups: Group[];
    currencies: { currency: string; gross: string; base: string; vat: string; gross_eur: string; fx_rate: string }[];
    total_base: string;
    total_vat: string;
    total_gross: string;
  };
  lines: Line[];
}

function currentMonth(): string {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}`;
}

function today(): string {
  return new Date().toISOString().slice(0, 10);
}

function emptyLine(): Line {
  return {
    account_number: "702",
    country: "DE",
    supply_kind: "goods",
    rate_kind: "standard",
    rate: "19",
    gross: "",
    currency: "EUR",
    delivery_date: "",
    fx_rate: "",
    quantity: "",
    order_no: "",
    description: "",
  };
}

export default function OssPage() {
  const { t } = useI18n();
  const [status, setStatus] = useState<Status | null>(null);
  const [countries, setCountries] = useState<Country[]>([]);
  const [month, setMonth] = useState(currentMonth());
  const [items, setItems] = useState<Report[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [editing, setEditing] = useState<Report | null>(null);
  const [date, setDate] = useState(today());
  const [lines, setLines] = useState<Line[]>([emptyLine()]);
  const [correctionOf, setCorrectionOf] = useState(0);
  const [otherNumber, setOtherNumber] = useState("");
  const [otherDate, setOtherDate] = useState("");
  const [otherPeriod, setOtherPeriod] = useState("");
  const [pv, setPv] = useState<Preview | null>(null);
  const [decl, setDecl] = useState<Declaration | null>(null);

  const load = useCallback(async (m: string) => {
    setError("");
    try {
      const [s, c, r, d] = await Promise.all([
        api.get<Status>("/v1/oss/status"),
        api.get<{ items: Country[] }>("/v1/oss/countries"),
        api.get<{ items: Report[] }>(`/v1/oss/reports?month=${m}`),
        api.get<Declaration>(`/v1/oss/declarations?month=${m}`),
      ]);
      setStatus(s);
      setCountries(c.items);
      setItems(r.items);
      setDecl(d);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load(month);
  }, [month, load]);

  useEffect(() => {
    const onChange = () => void load(month);
    window.addEventListener(ACTIVE_COMPANY_EVENT, onChange);
    return () => window.removeEventListener(ACTIVE_COMPANY_EVENT, onChange);
  }, [month, load]);

  const setLine = (i: number, patch: Partial<Line>) => {
    setLines((prev) => prev.map((l, idx) => (idx === i ? { ...l, ...patch } : l)));
    setPv(null);
  };

  const onCountry = (i: number, code: string) => {
    const c = countries.find((x) => x.code === code);
    const l = lines[i];
    setLine(i, {
      country: code,
      currency: c?.currency ?? l.currency,
      rate: c ? (l.rate_kind === "reduced" && c.reduced ? c.reduced : c.standard) : l.rate,
      supply_kind: c?.goods_only ? "goods" : l.supply_kind,
    });
  };

  const openNew = () => {
    setEditing(null);
    setDate(today());
    setLines([emptyLine()]);
    setCorrectionOf(0);
    setOtherNumber("");
    setOtherDate("");
    setOtherPeriod("");
    setPv(null);
    setError("");
  };

  const openEdit = async (r: Report) => {
    setError("");
    setPv(null);
    try {
      const full = await api.get<Report & { lines: Line[] }>(`/v1/oss/reports/${r.id}`);
      setEditing(full);
      setDate(full.report_date);
      setLines(full.lines.length > 0 ? full.lines : [emptyLine()]);
      setCorrectionOf(full.correction_of ?? 0);
      setOtherNumber(full.correction_number ?? "");
      setOtherDate(full.correction_date ?? "");
      setOtherPeriod(full.correction_period ?? "");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const body = () => ({
    report_date: date,
    correction_of: correctionOf,
    correction_number: correctionOf === -1 ? otherNumber : "",
    correction_date: correctionOf === -1 ? otherDate : "",
    correction_period: correctionOf === -1 ? otherPeriod : "",
    lines,
  });

  const saveDraft = async () => {
    setBusy(true);
    setError("");
    try {
      if (editing) {
        await api.patch(`/v1/oss/reports/${editing.id}`, body());
      } else {
        const created = await api.post<Report>("/v1/oss/reports", body());
        setEditing(created);
      }
      await load(month);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const preview = async () => {
    if (!editing) {
      await saveDraft();
    }
    const id = editing?.id;
    if (!id) return;
    setBusy(true);
    setError("");
    try {
      setPv(await api.get<Preview>(`/v1/oss/reports/${id}/preview`));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const confirm = async () => {
    if (!editing) return;
    setBusy(true);
    setError("");
    try {
      await api.post(`/v1/oss/reports/${editing.id}/create`);
      setEditing(null);
      setPv(null);
      await load(month);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      await load(month);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = (r: Report) => {
    if (!window.confirm(t("common.confirmDelete"))) return;
    void act(() => api.del(`/v1/oss/reports/${r.id}`));
  };

  const [showEditor, setShowEditor] = useState(false);
  const [paste, setPaste] = useState("");

  const importPaste = () => {
    const rows = paste.split(/\r?\n/).map((r) => r.trim()).filter(Boolean);
    if (rows.length === 0) return;
    const sep = rows[0].includes("\t") ? "\t" : rows[0].includes(";") ? ";" : ",";
    const out: Line[] = [];
    for (const row of rows) {
      const c = row.split(sep).map((x) => x.trim());
      if (/сметка|account/i.test(c[0])) continue;
      const num = (v: string | undefined) => (v ?? "").replace(/\s/g, "").replace(",", ".");
      const countryRaw = (c[2] ?? "").toUpperCase();
      const co = countries.find((x) => x.code === countryRaw) ?? countries.find((x) => x.name.toLowerCase() === (c[2] ?? "").toLowerCase());
      const supply = /услуг|service/i.test(c[3] ?? "") ? "services" : "goods";
      const rateKind = /намал|reduced/i.test(c[4] ?? "") ? "reduced" : "standard";
      out.push({
        account_number: c[0] || "702",
        country: co?.code ?? countryRaw,
        supply_kind: supply,
        rate_kind: rateKind,
        rate: num(c[5]) || (co ? (rateKind === "reduced" && co.reduced ? co.reduced : co.standard) : ""),
        gross: num(c[6]),
        currency: (c[7] || co?.currency || "EUR").toUpperCase(),
        delivery_date: c[8] ?? "",
        fx_rate: num(c[9]),
        quantity: num(c[11]),
        order_no: c[12] ?? "",
        description: c[13] ?? "",
      });
    }
    if (out.length > 0) {
      setLines((prev) => [...prev.filter((l) => l.gross !== ""), ...out]);
      setPaste("");
      setPv(null);
    }
  };

  return (
    <RequireAuth>
      <main className="content">
        <h1 className="page-title">{t("oss.title")}</h1>
        {status && !status.enabled && (
          <div className="card content" style={{ marginBottom: 14 }}>
            <p className="error-text">{t("oss.disabled")}</p>
            <p className="muted">{t("oss.enable_hint")}</p>
          </div>
        )}
        {error && <div className="error-text">{error}</div>}
        <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap", marginBottom: 12 }}>
          <input className="input" type="month" style={{ maxWidth: 180 }} value={month} onChange={(e) => setMonth(e.target.value)} />
          <button className="btn btn-primary" disabled={busy || !status?.enabled} onClick={() => { openNew(); setShowEditor(true); }}>
            {t("oss.new")}
          </button>
        </div>

        <div className="card">
          <div className="content table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>{t("oss.number")}</th>
                  <th>{t("oss.date")}</th>
                  <th>{t("oss.status")}</th>
                  <th className="num">{t("oss.lines")}</th>
                  <th className="num">{t("oss.base")}</th>
                  <th className="num">{t("oss.vat")}</th>
                  <th className="num">{t("oss.gross")}</th>
                  <th>{t("common.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {items.length === 0 && (
                  <tr><td colSpan={8} className="muted">{t("oss.no_reports")}</td></tr>
                )}
                {items.map((r) => (
                  <tr key={r.id}>
                    <td>{r.number}</td>
                    <td>{r.report_date}</td>
                    <td>
                      <span className={`badge ${r.status === "created" ? "badge-success" : "badge-warning"}`}>
                        {r.status === "created" ? t("oss.created") : t("oss.draft")}
                      </span>
                    </td>
                    <td className="num">{r.lines_count ?? 0}</td>
                    <td className="num">{r.total_base}</td>
                    <td className="num">{r.total_vat}</td>
                    <td className="num">{r.total_gross}</td>
                    <td>
                      <button type="button" className="btn btn-sm" onClick={() => { void openEdit(r); setShowEditor(true); }}>{t("oss.preview")}</button>{" "}
                      {r.status === "draft" && (
                        <button type="button" className="btn btn-sm btn-primary" disabled={busy} onClick={() => void act(() => api.post(`/v1/oss/reports/${r.id}/create`))}>{t("oss.create")}</button>
                      )}{" "}
                      <button type="button" className="btn btn-sm" disabled={busy} onClick={() => void act(() => api.post(`/v1/oss/reports/${r.id}/copy`))}>{t("oss.copy")}</button>{" "}
                      <button type="button" className="btn btn-sm" onClick={() => void downloadFile(`/v1/oss/reports/${r.id}/print?format=pdf`, `${r.number}.pdf`)}>{t("oss.pdf")}</button>{" "}
                      <button type="button" className="btn btn-sm btn-danger" disabled={busy} onClick={() => remove(r)}>{t("oss.delete")}</button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>

        {decl && decl.enabled && (
          <div className="card content" style={{ marginTop: 16 }}>
            <h3 className="section-title">{t("oss.declaration_title")}</h3>
            <p>
              {t("oss.expected")}: <strong>{decl.expected_base}</strong> EUR
              {decl.declaration && (
                <>
                  {" · "}{t("oss.declared")}: <strong>{decl.declared_base}</strong> EUR · {decl.declaration.number}{" "}
                  <span className={decl.matches ? "badge badge-success" : "badge badge-danger"}>
                    {decl.matches ? `✓ ${t("oss.matches")}` : `⚠ ${t("oss.mismatch")}`}
                  </span>
                </>
              )}
              {decl.drafts > 0 && <span className="error-text"> · {t("oss.has_drafts")}: {decl.drafts}</span>}
            </p>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <button type="button" className="btn btn-primary" disabled={busy || !!decl.declaration || decl.drafts > 0} onClick={() => void act(() => api.post("/v1/oss/declarations", { month }))}>
                {t("oss.declare")}
              </button>
              <button type="button" className="btn btn-danger" disabled={busy || !decl.declaration} onClick={() => void act(() => api.del(`/v1/oss/declarations?month=${month}`))}>
                {t("oss.delete_declaration")}
              </button>
            </div>
            <p className="muted" style={{ fontSize: 12, marginTop: 8 }}>{t("oss.declaration_hint")}</p>
          </div>
        )}

        <OssReturnPanel />

        {showEditor && (
          <div className="card content" style={{ marginTop: 16 }}>
            <h3 className="section-title">{editing ? `${t("oss.preview")} — ${editing.number}` : t("oss.new")}</h3>
            <div className="form-grid" style={{ marginBottom: 12 }}>
              <div className="field">
                <label className="label">{t("oss.date")}</label>
                <input className="input" type="date" value={date} disabled={editing?.status === "created"} onChange={(e) => { setDate(e.target.value); setPv(null); }} />
              </div>
              <div className="field">
                <label className="label">{t("oss.correction")}</label>
                <select className="select" value={correctionOf} disabled={editing?.status === "created"} onChange={(e) => setCorrectionOf(Number(e.target.value))}>
                  <option value={0}>{t("oss.no_correction")}</option>
                  {items.filter((x) => x.id !== editing?.id).map((x) => (
                    <option key={x.id} value={x.id}>{x.number}</option>
                  ))}
                  <option value={-1}>{t("oss.other_report")}</option>
                </select>
              </div>
              {correctionOf === -1 && (
                <>
                  <div className="field">
                    <label className="label">{t("oss.number")}</label>
                    <input className="input" value={otherNumber} onChange={(e) => setOtherNumber(e.target.value)} />
                  </div>
                  <div className="field">
                    <label className="label">{t("oss.date")}</label>
                    <input className="input" type="date" value={otherDate} onChange={(e) => setOtherDate(e.target.value)} />
                  </div>
                  <div className="field">
                    <label className="label">{t("oss.month")}</label>
                    <input className="input" type="month" value={otherPeriod} onChange={(e) => setOtherPeriod(e.target.value)} />
                  </div>
                </>
              )}
            </div>

            <div className="table-wrap">
              <table className="table">
                <thead>
                  <tr>
                    <th>{t("oss.account")}</th>
                    <th>{t("oss.country")}</th>
                    <th>{t("oss.supply")}</th>
                    <th>{t("oss.rate_kind")}</th>
                    <th className="num">{t("oss.rate")}</th>
                    <th className="num">{t("oss.gross_amount")}</th>
                    <th>{t("oss.currency")}</th>
                    <th>{t("oss.delivery_date")}</th>
                    <th className="num">{t("oss.fx")}</th>
                    <th className="num">{t("oss.base")}</th>
                    <th className="num">{t("oss.vat")}</th>
                    <th></th>
                  </tr>
                </thead>
                <tbody>
                  {lines.map((l, i) => (
                    <tr key={i}>
                      <td>
                        <select className="select" value={l.account_number} disabled={editing?.status === "created"} onChange={(e) => setLine(i, { account_number: e.target.value })}>
                          {["701", "702", "703", "706", "709"].map((a) => <option key={a} value={a}>{a}</option>)}
                        </select>
                      </td>
                      <td>
                        <select className="select" value={l.country} disabled={editing?.status === "created"} onChange={(e) => onCountry(i, e.target.value)}>
                          {countries.map((c) => <option key={c.code} value={c.code}>{c.code} — {c.name}</option>)}
                        </select>
                      </td>
                      <td>
                        <select className="select" value={l.supply_kind} disabled={editing?.status === "created"} onChange={(e) => setLine(i, { supply_kind: e.target.value })}>
                          <option value="goods">{t("oss.goods")}</option>
                          <option value="services">{t("oss.services")}</option>
                        </select>
                      </td>
                      <td>
                        <select className="select" value={l.rate_kind} disabled={editing?.status === "created"} onChange={(e) => {
                          const kind = e.target.value;
                          const c = countries.find((x) => x.code === l.country);
                          setLine(i, { rate_kind: kind, rate: c ? (kind === "reduced" && c.reduced ? c.reduced : c.standard) : l.rate });
                        }}>
                          <option value="standard">{t("oss.standard")}</option>
                          <option value="reduced">{t("oss.reduced")}</option>
                        </select>
                      </td>
                      <td><input className="input" style={{ maxWidth: 80 }} value={l.rate} disabled={editing?.status === "created"} onChange={(e) => setLine(i, { rate: e.target.value })} /></td>
                      <td><input className="input" style={{ maxWidth: 110 }} value={l.gross} disabled={editing?.status === "created"} onChange={(e) => setLine(i, { gross: e.target.value })} /></td>
                      <td><input className="input" style={{ maxWidth: 80 }} value={l.currency} disabled={editing?.status === "created"} onChange={(e) => setLine(i, { currency: e.target.value.toUpperCase() })} /></td>
                      <td><input className="input" type="date" value={l.delivery_date} disabled={editing?.status === "created"} onChange={(e) => setLine(i, { delivery_date: e.target.value })} /></td>
                      <td><input className="input" style={{ maxWidth: 100 }} value={l.fx_rate} placeholder="auto" disabled={editing?.status === "created"} onChange={(e) => setLine(i, { fx_rate: e.target.value })} /></td>
                      <td className="num">{l.base_eur ?? "—"}</td>
                      <td className="num">{l.vat_eur ?? "—"}</td>
                      <td>
                        <button type="button" className="btn btn-sm btn-danger" disabled={editing?.status === "created"} onClick={() => { setLines((prev) => prev.filter((_, idx) => idx !== i)); setPv(null); }}>×</button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <div style={{ marginTop: 10 }}>
              <label className="label">{t("oss.paste_label")}</label>
              <textarea className="textarea" rows={3} value={paste} placeholder={t("oss.paste_hint")} disabled={editing?.status === "created"} onChange={(e) => setPaste(e.target.value)} />
              <button type="button" className="btn btn-sm" style={{ marginTop: 6 }} disabled={!paste.trim() || editing?.status === "created"} onClick={importPaste}>{t("oss.paste_import")}</button>
            </div>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 10 }}>
              <button type="button" className="btn btn-sm" disabled={editing?.status === "created"} onClick={() => { setLines((prev) => [...prev, emptyLine()]); setPv(null); }}>{t("oss.add_line")}</button>
              <button type="button" className="btn" disabled={busy || editing?.status === "created"} onClick={() => void saveDraft()}>{t("oss.save_draft")}</button>
              <button type="button" className="btn" disabled={busy || !editing} onClick={() => void preview()}>{t("oss.preview")}</button>
              <button type="button" className="btn btn-primary" disabled={busy || !editing || editing.status === "created" || !pv || pv.errors.length > 0} onClick={() => void confirm()}>{t("oss.create")}</button>
              <button type="button" className="btn" onClick={() => { setShowEditor(false); setEditing(null); setPv(null); }}>{t("common.cancel")}</button>
            </div>

            {pv && pv.errors.length > 0 && (
              <div className="error-text" style={{ marginTop: 12 }}>
                {pv.errors.map((e, i) => <div key={i}>{t("oss.line")} {e.line}: {e.message}</div>)}
              </div>
            )}
            {pv && (
              <>
                <h4 className="section-title" style={{ marginTop: 14 }}>{t("oss.summary")}</h4>
                <table className="table">
                  <thead>
                    <tr>
                      <th>{t("oss.country")}</th>
                      <th>{t("oss.supply")}</th>
                      <th>{t("oss.rate_kind")}</th>
                      <th className="num">{t("oss.rate")}</th>
                      <th className="num">{t("oss.count")}</th>
                      <th className="num">{t("oss.base")}</th>
                      <th className="num">{t("oss.vat")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {pv.summary.groups.map((g, i) => (
                      <tr key={i}>
                        <td>{g.country} — {g.country_name}</td>
                        <td>{g.supply_kind === "services" ? t("oss.services") : t("oss.goods")}</td>
                        <td>{g.rate_kind === "reduced" ? t("oss.reduced") : t("oss.standard")}</td>
                        <td className="num">{g.rate}%</td>
                        <td className="num">{g.count}</td>
                        <td className="num">{g.base_eur}</td>
                        <td className="num">{g.vat_eur}</td>
                      </tr>
                    ))}
                    <tr>
                      <td colSpan={5}><strong>{t("oss.totals")}</strong></td>
                      <td className="num"><strong>{pv.summary.total_base}</strong></td>
                      <td className="num"><strong>{pv.summary.total_vat}</strong></td>
                    </tr>
                  </tbody>
                </table>
                <h4 className="section-title" style={{ marginTop: 14 }}>{t("oss.currencies")}</h4>
                <table className="table">
                  <thead>
                    <tr>
                      <th>{t("oss.currency")}</th>
                      <th className="num">{t("oss.gross_amount")}</th>
                      <th className="num">{t("oss.base")}</th>
                      <th className="num">{t("oss.vat")}</th>
                      <th className="num">{t("oss.fx")}</th>
                      <th className="num">{t("oss.gross")} (EUR)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {pv.summary.currencies.map((c, i) => (
                      <tr key={i}>
                        <td>{c.currency}</td>
                        <td className="num">{c.gross}</td>
                        <td className="num">{c.base}</td>
                        <td className="num">{c.vat}</td>
                        <td className="num">{c.fx_rate}</td>
                        <td className="num">{c.gross_eur}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </>
            )}
          </div>
        )}
      </main>
    </RequireAuth>
  );
}