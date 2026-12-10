"use client";

// Месечно производство: един запис за месеца върху участващите карти.
// „Сметката на месеца“ показва откъде идва себестойността; Прегледът смята
// без запис, Произведи осчетоводява един документ МЕСПР-мм.гггг.

import { useCallback, useEffect, useState } from "react";
import { api } from "../lib/api";
import { useI18n } from "./I18nProvider";

interface Monthly {
  id: number;
  month: string;
  status: string;
  data: Data;
  journal_entry_id: number;
  total_cost: string;
}

interface Data {
  cards: DCard[];
}

interface DCard {
  card_id: number;
  participates: number;
  wip_percent: string;
  wip_amount: string;
  share_percent: string;
  products: DProduct[];
  orders: DOrder[];
}

interface DProduct {
  product_id: number;
  recipe_id: number;
  quantity: string;
  coefficient: string;
  added: number;
  share_amount: string;
}

interface DOrder {
  order_id: number;
  participates: number;
}

interface Summary {
  cards: SCalc[];
  overhead_total: string;
  total_cost: string;
  entries: SEntry[];
}

interface SCalc {
  card_id: number;
  name: string;
  kind: string;
  materials: string;
  direct: string;
  overhead_share: string;
  wip_begin: string;
  wip_end: string;
  to_products: string;
  products: { product_id: number; order_id: number; quantity: string; materials: string; total: string; unit_cost: string }[];
}

interface SEntry {
  account_number: string;
  account_name: string;
  direction: string;
  amount: string;
}

function money(raw: string | undefined): string {
  const n = Number(String(raw ?? "").replace(",", "."));
  if (!Number.isFinite(n)) return raw || "0";
  return n.toLocaleString("bg-BG", { minimumFractionDigits: 2, maximumFractionDigits: 4 });
}

function currentMonth(): string {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}`;
}

export function MfgMonthlyTab({ fixedMonth }: { fixedMonth?: string }) {
  const { t } = useI18n();
  const [month, setMonth] = useState(fixedMonth ?? currentMonth());
  const [records, setRecords] = useState<Monthly[]>([]);
  const [open, setOpen] = useState<Monthly | null>(null);
  const [data, setData] = useState<Data>({ cards: [] });
  const [summary, setSummary] = useState<Summary | null>(null);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [showEntries, setShowEntries] = useState(false);
  const [names, setNames] = useState<Record<number, string>>({});

  const load = useCallback(async () => {
    try {
      const r = await api.get<{ items: Monthly[] }>("/v1/mfg-monthly");
      setRecords(r.items);
      const prods = await api.get<{ items: { id: number; name: string; code: string }[] }>("/v1/products");
      const map: Record<number, string> = {};
      for (const p of prods.items) map[p.id] = `${p.code ? p.code + " " : ""}${p.name}`;
      setNames(map);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!fixedMonth || open) return;
    const rec = records.find((r) => r.month === fixedMonth);
    if (rec) void openRec(rec.id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [records, fixedMonth]);

  const preview = useCallback(async (id: number) => {
    try {
      const s = await api.get<Summary>(`/v1/mfg-monthly/${id}/preview`);
      setSummary(s);
      setError("");
    } catch (e) {
      setSummary(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const openRec = async (id: number) => {
    try {
      const r = await api.get<Monthly>(`/v1/mfg-monthly/${id}`);
      setOpen(r);
      setData(r.data ?? { cards: [] });
      await preview(id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const createDraft = async () => {
    setSaving(true);
    setError("");
    try {
      const r = await api.post<Monthly>("/v1/mfg-monthly", { month });
      await load();
      await openRec(r.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const save = async () => {
    if (!open) return;
    setSaving(true);
    setError("");
    try {
      const r = await api.patch<Monthly>(`/v1/mfg-monthly/${open.id}`, { data });
      setOpen(r);
      await preview(open.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const run = async () => {
    if (!open) return;
    setSaving(true);
    setError("");
    try {
      await save();
      const r = await api.post<Monthly>(`/v1/mfg-monthly/${open.id}/run`);
      setOpen(r);
      await load();
      await preview(open.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const unpost = async () => {
    if (!open) return;
    if (!window.confirm(t("common.confirmDelete"))) return;
    try {
      const r = await api.post<Monthly>(`/v1/mfg-monthly/${open.id}/unpost`);
      setOpen(r);
      await load();
      await preview(open.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const delDraft = async () => {
    if (!open) return;
    if (!window.confirm(t("common.confirmDelete"))) return;
    try {
      await api.del(`/v1/mfg-monthly/${open.id}`);
      setOpen(null);
      setSummary(null);
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const setCard = (i: number, patch: Partial<DCard>) => {
    setData({ cards: data.cards.map((c, j) => (j === i ? { ...c, ...patch } : c)) });
  };

  const draft = open?.status === "draft";

  if (open) {
    return (
      <div>
        <div className="page-head">
          <h1 className="page-title">{t("mfg.monthly")} {open.month}</h1>
          <div className="icon-actions">
            <button className="btn" onClick={() => { setOpen(null); setSummary(null); }}>{t("common.back")}</button>
            {draft && (
              <>
                <button className="btn" disabled={saving} onClick={() => void save()}>{t("mfg.save_draft")}</button>
                <button className="btn btn-primary" disabled={saving} onClick={() => void run()}>{t("mfg.monthly.run")}</button>
                <button className="btn btn-danger" disabled={saving} onClick={() => void delDraft()}>{t("common.delete")}</button>
              </>
            )}
            {!draft && (
              <button className="btn btn-danger" disabled={saving} onClick={() => void unpost()}>{t("mfg.monthly.unpost")}</button>
            )}
          </div>
        </div>
        {error && <div className="error-text">{error}</div>}
        <div className="muted" style={{ marginBottom: 12 }}>{t(`mfg.status.${open.status}`)}</div>

        {data.cards.map((c, i) => {
          const sc = summary?.cards.find((x) => x.card_id === c.card_id);
          return (
            <div className="card content" key={c.card_id} style={{ marginBottom: 18 }}>
              <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap" }}>
                {draft && (
                  <label style={{ display: "flex", gap: 6, alignItems: "center" }}>
                    <input type="checkbox" checked={c.participates !== 0} onChange={(e) => setCard(i, { participates: e.target.checked ? 1 : 0 })} />
                    {t("mfg.monthly.participates")}
                  </label>
                )}
                <strong>{sc?.name ?? `#${c.card_id}`}</strong>
                <span className="muted">{sc ? t(`mfg.card.kind.${sc.kind}`) : ""}</span>
              </div>
              <table className="table" style={{ marginTop: 10 }}>
                <thead>
                  <tr>
                    <th>{t("mfg.output")}</th>
                    <th className="num">{t("mfg.qty")}</th>
                    {sc?.kind === "actual" && <th className="num">{t("mfg.card.coefficient")}</th>}
                    {sc?.kind === "actual" && <th className="num">{t("mfg.monthly.share_amount")}</th>}
                    <th className="num">{t("mfg.monthly.materials")}</th>
                    <th className="num">{t("mfg.total_cost")}</th>
                    <th className="num">{t("mfg.per_unit")}</th>
                  </tr>
                </thead>
                <tbody>
                  {c.products.map((p, j) => {
                    const sp = sc?.products.find((x) => x.product_id === p.product_id && x.order_id === 0);
                    return (
                      <tr key={`${p.product_id}-${j}`}>
                        <td>{names[p.product_id] ?? `#${p.product_id}`}{p.added ? ` (${t("mfg.added")})` : ""}</td>
                        <td className="num">
                          {draft ? (
                            <input className="input" style={{ maxWidth: 100 }} value={p.quantity} onChange={(e) => {
                              const products = c.products.slice();
                              products[j] = { ...p, quantity: e.target.value };
                              setCard(i, { products });
                            }} />
                          ) : money(p.quantity)}
                        </td>
                        {sc?.kind === "actual" && (
                          <td className="num">
                            {draft ? (
                              <input className="input" style={{ maxWidth: 80 }} value={p.coefficient} onChange={(e) => {
                                const products = c.products.slice();
                                products[j] = { ...p, coefficient: e.target.value };
                                setCard(i, { products });
                              }} />
                            ) : p.coefficient}
                          </td>
                        )}
                        {sc?.kind === "actual" && (
                          <td className="num">
                            {draft ? (
                              <input className="input" style={{ maxWidth: 100 }} value={p.share_amount} onChange={(e) => {
                                const products = c.products.slice();
                                products[j] = { ...p, share_amount: e.target.value };
                                setCard(i, { products });
                              }} />
                            ) : money(p.share_amount)}
                          </td>
                        )}
                        <td className="num">{money(sp?.materials)}</td>
                        <td className="num">{money(sp?.total)}</td>
                        <td className="num">{money(sp?.unit_cost)}</td>
                      </tr>
                    );
                  })}
                  {(c.orders ?? []).map((o, j) => {
                    const sp = sc?.products.find((x) => x.order_id === o.order_id);
                    return (
                      <tr key={`o-${o.order_id}`}>
                        <td>
                          {draft && (
                            <input type="checkbox" checked={o.participates !== 0} onChange={(e) => {
                              const orders = c.orders.slice();
                              orders[j] = { ...o, participates: e.target.checked ? 1 : 0 };
                              setCard(i, { orders });
                            }} />
                          )}
                          {t("mfg.order")} #{o.order_id} {sp ? names[sp.product_id] : ""}
                        </td>
                        <td className="num">{money(sp?.quantity)}</td>
                        {sc?.kind === "actual" && <td />}
                        {sc?.kind === "actual" && <td />}
                        <td className="num">{money(sp?.materials)}</td>
                        <td className="num">{money(sp?.total)}</td>
                        <td className="num">{money(sp?.unit_cost)}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
              {draft && (
                <div className="form-grid" style={{ marginTop: 10 }}>
                  <div className="field">
                    <label className="label">{t("mfg.monthly.wip_percent")}</label>
                    <input className="input" value={c.wip_percent} onChange={(e) => setCard(i, { wip_percent: e.target.value, wip_amount: "" })} />
                  </div>
                  <div className="field">
                    <label className="label">{t("mfg.monthly.wip_amount")}</label>
                    <input className="input" value={c.wip_amount} onChange={(e) => setCard(i, { wip_amount: e.target.value, wip_percent: "" })} />
                  </div>
                  <div className="field">
                    <label className="label">{t("mfg.monthly.share")}</label>
                    <input className="input" value={c.share_percent} onChange={(e) => setCard(i, { share_percent: e.target.value })} />
                  </div>
                </div>
              )}
              {sc && (
                <p className="muted" style={{ marginTop: 8 }}>
                  {t("mfg.monthly.materials")}: {money(sc.materials)} · {t("mfg.monthly.direct")}: {money(sc.direct)} ·{" "}
                  {t("mfg.monthly.overhead")}: {money(sc.overhead_share)} · {t("mfg.monthly.wip_begin")}: {money(sc.wip_begin)} ·{" "}
                  {t("mfg.monthly.wip_end")}: {money(sc.wip_end)} · <strong>{t("mfg.monthly.to_products")}: {money(sc.to_products)}</strong>
                </p>
              )}
            </div>
          );
        })}

        {summary && (
          <div className="card content">
            <p>
              {t("mfg.monthly.overhead_total")}: {money(summary.overhead_total)} ·{" "}
              <strong>{t("mfg.total_cost")}: {money(summary.total_cost)}</strong>
            </p>
            <button type="button" className="btn btn-sm" onClick={() => setShowEntries(!showEntries)}>
              {showEntries ? "▾" : "▸"} {t("mfg.expected_entries")}
            </button>
            {showEntries && (
              <div className="table-wrap" style={{ marginTop: 10 }}>
                <table className="table">
                  <thead>
                    <tr>
                      <th>{t("mfg.debit")}</th>
                      <th>{t("mfg.credit")}</th>
                      <th className="num">{t("mfg.amount")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {summary.entries.map((e, i) => (
                      <tr key={i}>
                        <td>{e.direction === "debit" ? `${e.account_number} ${e.account_name}` : ""}</td>
                        <td>{e.direction === "credit" ? `${e.account_number} ${e.account_name}` : ""}</td>
                        <td className="num">{money(e.amount)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        )}
      </div>
    );
  }

  if (fixedMonth && !open) {
    return (
      <div className="card content">
        <p className="muted">{t("mfg.monthly.none")}</p>
        <button className="btn btn-primary" disabled={saving} onClick={() => void createDraft()}>{t("mfg.monthly.new")}</button>
        {error && <div className="error-text" style={{ marginTop: 8 }}>{error}</div>}
      </div>
    );
  }

  return (
    <div>
      <div className="page-head" style={{ marginBottom: 10 }}>
        <input className="input" type="month" style={{ maxWidth: 180 }} value={month} onChange={(e) => setMonth(e.target.value)} />
        <button className="btn btn-primary" disabled={saving || !month} onClick={() => void createDraft()}>{t("mfg.monthly.new")}</button>
      </div>
      {error && <div className="error-text">{error}</div>}
      <div className="card">
        <div className="content table-wrap">
          {records.length === 0 ? (
            <div className="muted">{t("common.empty")}</div>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>{t("mfg.monthly.month")}</th>
                  <th>{t("mfg.status_col")}</th>
                  <th className="num">{t("mfg.total_cost")}</th>
                  <th>{t("common.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {records.map((r) => (
                  <tr key={r.id}>
                    <td>{r.month}</td>
                    <td>{t(`mfg.status.${r.status}`)}</td>
                    <td className="num">{money(r.total_cost)}</td>
                    <td>
                      <button className="btn btn-sm" onClick={() => void openRec(r.id)}>{t("mfg.open")}</button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
    </div>
  );
}