"use client";

// Преглед и производство на поръчка: групи продукти (рецепта + количество),
// корекции на фактически вложеното, наличност към датата (Нужно–Налично–Липсва)
// и очаквана контировка. Черновата се редактира; завършената е само за четене.

import { useCallback, useEffect, useState } from "react";
import { api, API_BASE, getToken } from "../lib/api";
import { formatBgDate } from "../lib/dates";
import { CompanyLocation } from "../lib/locations";
import { useI18n } from "./I18nProvider";
import { unitSymbol } from "../lib/units";

export interface Product {
  id: number;
  name: string;
  code: string;
  unit: string;
  is_inventory: number;
  stock_quantity: string;
  inventory_account_id: number;
  revenue_account_id: number;
}

export interface OrderLine {
  id: number;
  product_id: number;
  product_name: string;
  quantity: string;
  unit: string;
  unit_cost: string;
  amount: string;
  recipe_quantity: string;
  removed: number;
  added: number;
  order_product_id: number;
}

export interface OrderGroup {
  id: number;
  recipe_id: number;
  product_id: number;
  quantity: string;
  line_no: number;
}

export interface Order {
  id: number;
  number: string;
  recipe_id: number;
  output_product_id: number;
  quantity: string;
  location_id: number;
  order_date: string;
  status: string;
  notes: string;
  material_cost: string;
  kind: string;
  writeoff_account_id: number;
  products?: OrderGroup[];
  lines?: OrderLine[];
}

interface PreviewLine {
  line_id: number;
  order_product_id: number;
  product_id: number;
  product_name: string;
  need: string;
  available: string;
  missing: string;
  unit_cost: string;
  amount: string;
}

interface PreviewGroup {
  order_product_id: number;
  product_id: number;
  product_name: string;
  quantity: string;
  total_cost: string;
  unit_cost: string;
}

interface PreviewEntry {
  debit_number: string;
  debit_name: string;
  credit_number: string;
  credit_name: string;
  amount: string;
}

interface Preview {
  lines: PreviewLine[];
  groups: PreviewGroup[];
  total_cost: string;
  unit_cost: string;
  shortage: boolean;
  entries: PreviewEntry[];
  entries_note: string;
}

function money(raw: string | undefined): string {
  const n = Number(String(raw ?? "").replace(",", "."));
  if (!Number.isFinite(n)) return raw || "0";
  return n.toLocaleString("bg-BG", { minimumFractionDigits: 2, maximumFractionDigits: 4 });
}

function num(raw: string | undefined): number {
  const n = Number(String(raw ?? "").replace(",", "."));
  return Number.isFinite(n) ? n : 0;
}

function pname(products: Product[], id: number): string {
  const p = products.find((x) => x.id === id);
  return p ? `${p.code ? p.code + " " : ""}${p.name}` : `#${id}`;
}

interface Props {
  order: Order;
  products: Product[];
  locations: CompanyLocation[];
  onClose: () => void;
  onUpdated: (o: Order) => void;
  onReload: () => Promise<void>;
}

export function ProductionOrderDetail({ order, products, locations, onClose, onUpdated, onReload }: Props) {
  const { t } = useI18n();
  const draft = order.status === "draft";
  const [head, setHead] = useState({ location_id: order.location_id, order_date: order.order_date, notes: order.notes });
  const [groups, setGroups] = useState<OrderGroup[]>(order.products ?? []);
  const [lines, setLines] = useState<OrderLine[]>(order.lines ?? []);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [showEntries, setShowEntries] = useState(false);
  const [addMat, setAddMat] = useState<{ gid: number; product_id: number; quantity: string }>({ gid: 0, product_id: 0, quantity: "1" });
  const [files, setFiles] = useState<{ id: number; name: string; mime: string; size: number }[]>([]);

  const loadFiles = useCallback(async (id: number) => {
    try {
      const r = await api.get<{ items: { id: number; name: string; mime: string; size: number }[] }>(`/v1/production-orders/${id}/files`);
      setFiles(r.items);
    } catch {
      setFiles([]);
    }
  }, []);

  useEffect(() => {
    void loadFiles(order.id);
  }, [order.id, loadFiles]);

  const attach = async (file: File) => {
    setError("");
    const data = await new Promise<string>((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(String(r.result).split(",")[1] ?? "");
      r.onerror = () => reject(new Error("файлът не се чете"));
      r.readAsDataURL(file);
    });
    try {
      await api.post(`/v1/production-orders/${order.id}/files`, { name: file.name, data });
      await loadFiles(order.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const blobFetch = async (path: string): Promise<Blob> => {
    const res = await fetch(`${API_BASE}${path}`, { headers: { Authorization: `Bearer ${getToken()}` } });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.blob();
  };

  const download = async (fid: number, name: string) => {
    try {
      const blob = await blobFetch(`/v1/production-orders/${order.id}/files/${fid}`);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = name;
      a.click();
      URL.revokeObjectURL(url);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const printPdf = async () => {
    try {
      const blob = await blobFetch(`/v1/production-orders/${order.id}/print?format=pdf`);
      const url = URL.createObjectURL(blob);
      window.open(url, "_blank");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const delFile = async (fid: number) => {
    try {
      await api.del(`/v1/production-orders/${order.id}/files/${fid}`);
      await loadFiles(order.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const copyOrder = async () => {
    setSaving(true);
    setError("");
    try {
      const n = await api.post<Order>(`/v1/production-orders/${order.id}/copy`);
      onUpdated(n);
      await onReload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const unpost = async () => {
    if (!window.confirm(t("common.confirmDelete"))) return;
    setSaving(true);
    setError("");
    try {
      const n = await api.post<Order>(`/v1/production-orders/${order.id}/unpost`);
      onUpdated(n);
      await onReload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  useEffect(() => {
    setHead({ location_id: order.location_id, order_date: order.order_date, notes: order.notes });
    setGroups(order.products ?? []);
    setLines(order.lines ?? []);
    setDirty(false);
    setError("");
  }, [order]);

  const fetchPreview = useCallback(async (id: number) => {
    try {
      const p = await api.get<Preview>(`/v1/production-orders/${id}/preview`);
      setPreview(p);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    if (draft) void fetchPreview(order.id);
    else setPreview(null);
  }, [order.id, draft, fetchPreview]);

  const save = async (): Promise<Order | null> => {
    setSaving(true);
    setError("");
    try {
      const payload = {
        location_id: Number(head.location_id),
        order_date: head.order_date,
        notes: head.notes,
        products: groups.map((g) => ({
          id: g.id > 0 ? g.id : undefined,
          recipe_id: g.recipe_id,
          quantity: g.quantity.replace(",", "."),
        })),
        lines: lines.map((l) => ({
          id: l.id > 0 ? l.id : undefined,
          order_product_id: l.order_product_id,
          product_id: l.product_id,
          quantity: l.quantity.replace(",", "."),
          removed: l.removed,
        })),
      };
      const upd = await api.patch<Order>(`/v1/production-orders/${order.id}`, payload);
      onUpdated(upd);
      setGroups(upd.products ?? []);
      setLines(upd.lines ?? []);
      setHead({ location_id: upd.location_id, order_date: upd.order_date, notes: upd.notes });
      setDirty(false);
      await fetchPreview(order.id);
      return upd;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return null;
    } finally {
      setSaving(false);
    }
  };

  const produce = async () => {
    const upd = await save();
    if (!upd) return;
    setSaving(true);
    setError("");
    try {
      const done = await api.post<Order>(`/v1/production-orders/${order.id}/confirm`);
      onUpdated(done);
      await onReload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      await fetchPreview(order.id);
    } finally {
      setSaving(false);
    }
  };

  const del = async () => {
    if (!window.confirm(t("common.confirmDelete"))) return;
    try {
      await api.del(`/v1/production-orders/${order.id}`);
      onClose();
      await onReload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const setLine = (i: number, patch: Partial<OrderLine>) => {
    setLines(lines.map((l, j) => (j === i ? { ...l, ...patch } : l)));
    setDirty(true);
  };

  const removeLine = (i: number) => {
    const l = lines[i];
    if (l.added) {
      setLines(lines.filter((_, j) => j !== i));
    } else {
      setLine(i, { removed: 1 });
      return;
    }
    setDirty(true);
  };

  const addMaterial = (gid: number) => {
    const p = products.find((x) => x.id === addMat.product_id);
    if (!p || num(addMat.quantity) <= 0) return;
    if (lines.some((l) => l.order_product_id === gid && l.product_id === p.id)) return;
    setLines([
      ...lines,
      {
        id: 0,
        order_product_id: gid,
        product_id: p.id,
        product_name: p.name,
        quantity: addMat.quantity.replace(",", "."),
        unit: p.unit,
        unit_cost: "0",
        amount: "0",
        recipe_quantity: "0",
        removed: 0,
        added: 1,
      },
    ]);
    setAddMat({ gid: 0, product_id: 0, quantity: "1" });
    setDirty(true);
  };

  const pv = (l: OrderLine): PreviewLine | undefined =>
    preview?.lines.find((x) => (l.id > 0 ? x.line_id === l.id : x.order_product_id === l.order_product_id && x.product_id === l.product_id));
  const pg = (gid: number): PreviewGroup | undefined => preview?.groups.find((x) => x.order_product_id === gid);

  const invProducts = products.filter((p) => p.is_inventory);
  const shortage = preview?.shortage ?? false;

  return (
    <div>
      <div className="page-head">
        <h1 className="page-title">
          {t("mfg.order")} {order.number}
        </h1>
        <div className="icon-actions">
          <button className="btn" onClick={onClose}>{t("common.back")}</button>
          <button className="btn" disabled={saving} onClick={() => void printPdf()}>{t("mfg.print")}</button>
          <button className="btn" disabled={saving} onClick={() => void copyOrder()}>{t("mfg.copy_order")}</button>
          {draft && (
            <>
              <button className="btn" disabled={saving} onClick={() => void save()}>{t("mfg.save_draft")}</button>
              <button className="btn btn-primary" disabled={saving || (shortage && !dirty)} onClick={() => void produce()}>
                {t("mfg.produce")}
              </button>
              <button className="btn btn-danger" disabled={saving} onClick={() => void del()}>{t("common.delete")}</button>
            </>
          )}
          {!draft && (
            <button className="btn btn-danger" disabled={saving} onClick={() => void unpost()}>{t("mfg.unpost")}</button>
          )}
        </div>
      </div>
      {error && <div className="error-text">{error}</div>}

      <div className="card content" style={{ marginBottom: 18 }}>
        <div className="muted">
          {t(`mfg.status.${order.status}`)} · {t(`mfg.kind.${order.kind || "production"}`)} · {formatBgDate(order.order_date)} ·{" "}
          {locations.find((l) => l.id === order.location_id)?.name ?? order.location_id}
        </div>
        {order.kind && order.kind !== "production" && (
          <p className="muted" style={{ margin: "6px 0 0" }}>{t("mfg.kit_hint")}</p>
        )}
        {draft && (
          <div className="form-grid" style={{ marginTop: 10 }}>
            <div className="field">
              <label className="label">{t("mfg.location")} *</label>
              <select className="input" value={head.location_id} onChange={(e) => { setHead({ ...head, location_id: Number(e.target.value) }); setDirty(true); }}>
                {locations.map((l) => (
                  <option key={l.id} value={l.id}>{l.name}</option>
                ))}
              </select>
            </div>
            <div className="field">
              <label className="label">{t("mfg.date")}</label>
              <input className="input" type="date" value={head.order_date} onChange={(e) => { setHead({ ...head, order_date: e.target.value }); setDirty(true); }} />
            </div>
          </div>
        )}
        {draft && <p className="muted" style={{ margin: "8px 0 0" }}>{t("mfg.qty_reset_hint")}</p>}
        {!draft && (
          <p>
            {t("mfg.material_cost")}: {money(order.material_cost)}
          </p>
        )}
      </div>

      {draft && shortage && !dirty && <div className="error-text" style={{ marginBottom: 12 }}>{t("mfg.shortage")}</div>}
      {draft && dirty && <div className="muted" style={{ marginBottom: 12 }}>{t("mfg.unsaved")}</div>}

      {groups.map((g) => {
        const glines = lines.filter((l) => l.order_product_id === g.id);
        const sum = pg(g.id);
        return (
          <div className="card" key={g.id > 0 ? g.id : `new-${g.recipe_id}`} style={{ marginBottom: 18 }}>
            <div className="content" style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap", paddingBottom: 6 }}>
              <strong>{pname(products, g.product_id)}</strong>
              {draft ? (
                <input
                  className="input"
                  style={{ maxWidth: 110 }}
                  value={g.quantity}
                  onChange={(e) => { setGroups(groups.map((x) => (x === g ? { ...x, quantity: e.target.value } : x))); setDirty(true); }}
                />
              ) : (
                <span className="muted">× {money(g.quantity)}</span>
              )}
              {sum && (
                <span className="muted">
                  {t("mfg.total_cost")}: {money(sum.total_cost)} · {t("mfg.per_unit")}: {money(sum.unit_cost)}
                </span>
              )}
            </div>
            <div className="content table-wrap">
              <table className="table">
                <thead>
                  <tr>
                    <th>{t("mfg.material")}</th>
                    <th className="num">{t("mfg.norm")}</th>
                    <th className="num">{t("mfg.actual")}</th>
                    <th>{t("mfg.unit")}</th>
                    {draft && <th className="num">{t("mfg.available")}</th>}
                    {draft && <th className="num">{t("mfg.missing")}</th>}
                    <th className="num">{t("mfg.unit_cost")}</th>
                    <th className="num">{t("mfg.amount")}</th>
                    {draft && <th />}
                  </tr>
                </thead>
                <tbody>
                  {glines.map((l) => {
                    const i = lines.indexOf(l);
                    const p = pv(l);
                    const corrected = num(l.recipe_quantity) > 0 && num(l.quantity) !== num(l.recipe_quantity);
                    const missing = num(p?.missing) > 0;
                    return (
                      <tr key={l.id > 0 ? l.id : `new-${l.product_id}`} style={l.removed ? { opacity: 0.55 } : undefined}>
                        <td style={l.removed ? { textDecoration: "line-through" } : undefined}>
                          {l.product_name || pname(products, l.product_id)}
                          {l.removed ? ` (${t("mfg.removed")})` : l.added ? ` (${t("mfg.added")})` : ""}
                        </td>
                        <td className="num">{num(l.recipe_quantity) > 0 ? money(l.recipe_quantity) : "—"}</td>
                        <td className="num">
                          {draft && !l.removed ? (
                            <input
                              className="input"
                              style={{ maxWidth: 110, textAlign: "right" }}
                              value={l.quantity}
                              onChange={(e) => setLine(i, { quantity: e.target.value })}
                            />
                          ) : (
                            money(l.quantity)
                          )}
                          {draft && !l.removed && corrected && (
                            <button type="button" className="btn btn-sm" style={{ marginLeft: 6 }} onClick={() => setLine(i, { quantity: l.recipe_quantity })}>
                              {t("mfg.return_norm")}
                            </button>
                          )}
                        </td>
                        <td>{unitSymbol(l.unit)}</td>
                        {draft && <td className="num">{p ? money(p.available) : "—"}</td>}
                        {draft && (
                          <td className="num" style={missing ? { color: "var(--danger, #c0392b)", fontWeight: 600 } : undefined}>
                            {p ? money(p.missing) : "—"}
                          </td>
                        )}
                        <td className="num">{money(draft ? p?.unit_cost ?? l.unit_cost : l.unit_cost)}</td>
                        <td className="num">{money(draft ? p?.amount ?? l.amount : l.amount)}</td>
                        {draft && (
                          <td>
                            {l.removed ? (
                              <button type="button" className="btn btn-sm" onClick={() => setLine(i, { removed: 0 })}>{t("mfg.restore")}</button>
                            ) : (
                              <button type="button" className="btn btn-sm btn-danger" title={t("common.delete")} onClick={() => removeLine(i)}>✕</button>
                            )}
                          </td>
                        )}
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            {draft && (
              <div className="content" style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap", paddingTop: 10 }}>
                <select
                  className="input"
                  style={{ maxWidth: 280 }}
                  value={addMat.gid === g.id ? addMat.product_id : 0}
                  onChange={(e) => setAddMat({ gid: g.id, product_id: Number(e.target.value), quantity: addMat.gid === g.id ? addMat.quantity : "1" })}
                >
                  <option value={0}>— {t("mfg.add_material")} —</option>
                  {invProducts
                    .filter((p) => !glines.some((l) => l.product_id === p.id))
                    .map((p) => (
                      <option key={p.id} value={p.id}>{pname(products, p.id)}</option>
                    ))}
                </select>
                <input
                  className="input"
                  style={{ maxWidth: 100 }}
                  value={addMat.gid === g.id ? addMat.quantity : "1"}
                  onChange={(e) => setAddMat({ gid: g.id, product_id: addMat.gid === g.id ? addMat.product_id : 0, quantity: e.target.value })}
                />
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={addMat.gid !== g.id || !addMat.product_id || num(addMat.quantity) <= 0}
                  onClick={() => addMaterial(g.id)}
                >
                  + {t("mfg.add_material")}
                </button>
              </div>
            )}
          </div>
        );
      })}

      {draft && preview && (
        <div className="card content" style={{ marginTop: 18 }}>
          <p>
            <strong>{t("mfg.total_cost")}: {money(preview.total_cost)}</strong>
          </p>
          {preview.entries_note && <div className="error-text">{preview.entries_note}</div>}
          {preview.entries.length > 0 && (
            <>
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
                      {preview.entries.map((e, i) => (
                        <tr key={i}>
                          <td>{e.debit_number} {e.debit_name}</td>
                          <td>{e.credit_number} {e.credit_name}</td>
                          <td className="num">{money(e.amount)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </>
          )}
        </div>
      )}
      <div className="card content" style={{ marginTop: 18 }}>
        <h3 className="section-title">{t("mfg.files")}</h3>
        {files.length === 0 ? (
          <div className="muted">{t("common.empty")}</div>
        ) : (
          <table className="table">
            <tbody>
              {files.map((f) => (
                <tr key={f.id}>
                  <td>{f.name}</td>
                  <td className="num">{(f.size / 1024).toFixed(0)} KB</td>
                  <td>
                    <div className="icon-actions">
                      <button type="button" className="btn btn-sm" onClick={() => void download(f.id, f.name)}>{t("mfg.download")}</button>
                      <button type="button" className="btn btn-sm btn-danger" onClick={() => void delFile(f.id)}>✕</button>
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        <label className="btn btn-sm" style={{ marginTop: 10, display: "inline-block" }}>
          + {t("mfg.attach")}
          <input
            type="file"
            accept=".pdf,.jpg,.jpeg,.png,.xls,.xlsx,.doc,.docx"
            style={{ display: "none" }}
            onChange={(e) => {
              const f = e.target.files?.[0];
              if (f) void attach(f);
              e.target.value = "";
            }}
          />
        </label>
      </div>
    </div>
  );
}