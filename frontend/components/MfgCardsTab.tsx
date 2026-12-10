"use client";

// Месечни производствени карти: сметка за производство, преки разходи по
// икономически елементи и продукти (рецепти или коефициенти). Общите
// производствени разходи са отделна настройка за фирмата.

import { FormEvent, useCallback, useEffect, useState } from "react";
import { api, fetchAll } from "../lib/api";
import { useI18n } from "./I18nProvider";
import { IconButton } from "./IconButton";

interface Account {
  id: number;
  number: string;
  name: string;
}

interface Recipe {
  id: number;
  name: string;
  code: string;
  is_active: number;
  output_product_id: number;
}

interface Product {
  id: number;
  name: string;
  code: string;
  is_inventory: number;
}

interface CardProduct {
  id?: number;
  recipe_id: number;
  product_id: number;
  coefficient: string;
}

interface Card {
  id: number;
  name: string;
  kind: string;
  account_id: number;
  mat_account_id: number;
  services_account_id: number;
  depreciation_account_id: number;
  wages_account_id: number;
  insurance_account_id: number;
  taxes_account_id: number;
  other_account_id: number;
  is_active: number;
  products?: CardProduct[];
}

const SLOTS: { key: keyof Card; label: string }[] = [
  { key: "mat_account_id", label: "mfg.card.mat" },
  { key: "services_account_id", label: "mfg.card.services" },
  { key: "depreciation_account_id", label: "mfg.card.depreciation" },
  { key: "wages_account_id", label: "mfg.card.wages" },
  { key: "insurance_account_id", label: "mfg.card.insurance" },
  { key: "taxes_account_id", label: "mfg.card.taxes" },
  { key: "other_account_id", label: "mfg.card.other" },
];

const emptyCard = (): Card => ({
  id: 0,
  name: "",
  kind: "recipes",
  account_id: 0,
  mat_account_id: 0,
  services_account_id: 0,
  depreciation_account_id: 0,
  wages_account_id: 0,
  insurance_account_id: 0,
  taxes_account_id: 0,
  other_account_id: 0,
  is_active: 1,
  products: [],
});

export function MfgCardsTab() {
  const { t } = useI18n();
  const [cards, setCards] = useState<Card[]>([]);
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [recipes, setRecipes] = useState<Recipe[]>([]);
  const [products, setProducts] = useState<Product[]>([]);
  const [error, setError] = useState("");
  const [modal, setModal] = useState(false);
  const [form, setForm] = useState<Card>(emptyCard());
  const [ohModal, setOhModal] = useState(false);
  const [oh, setOh] = useState<Record<string, number>>({});
  const [saving, setSaving] = useState(false);

  const load = useCallback(async () => {
    setError("");
    try {
      const [c, a, r, p] = await Promise.all([
        api.get<{ items: Card[] }>("/v1/mfg-cards"),
        fetchAll<Account>("/v1/accounts"),
        fetchAll<Recipe>("/v1/recipes"),
        fetchAll<Product>("/v1/products"),
      ]);
      setCards(c.items);
      setAccounts(a);
      setRecipes(r);
      setProducts(p);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const accLabel = (id: number) => {
    const a = accounts.find((x) => x.id === id);
    return a ? `${a.number} ${a.name}` : "—";
  };

  const save = async (e: FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setError("");
    try {
      const payload = { ...form, products: form.products ?? [] };
      if (form.id > 0) await api.patch(`/v1/mfg-cards/${form.id}`, payload);
      else await api.post("/v1/mfg-cards", payload);
      setModal(false);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const del = async (id: number) => {
    if (!window.confirm(t("common.confirmDelete"))) return;
    try {
      await api.del(`/v1/mfg-cards/${id}`);
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const openOh = async () => {
    try {
      const o = await api.get<Record<string, number>>("/v1/mfg-overhead");
      setOh(o);
      setOhModal(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const saveOh = async (e: FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setError("");
    try {
      await api.put("/v1/mfg-overhead", oh);
      setOhModal(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const accSelect = (value: number, onChange: (v: number) => void) => (
    <select className="input" value={value} onChange={(e) => onChange(Number(e.target.value))}>
      <option value={0}>—</option>
      {accounts.map((a) => (
        <option key={a.id} value={a.id}>{a.number} {a.name}</option>
      ))}
    </select>
  );

  return (
    <div>
      <div className="page-head" style={{ marginBottom: 10 }}>
        <button className="btn" onClick={() => void openOh()}>{t("mfg.overhead")}</button>
        <button className="btn btn-primary" onClick={() => { setForm(emptyCard()); setModal(true); }}>{t("mfg.new_card")}</button>
      </div>
      {error && <div className="error-text">{error}</div>}
      <div className="card">
        <div className="content table-wrap">
          {cards.length === 0 ? (
            <div className="muted">{t("common.empty")}</div>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>{t("mfg.card")}</th>
                  <th>{t("mfg.kind")}</th>
                  <th>{t("mfg.card.account")}</th>
                  <th>{t("mfg.status_col")}</th>
                  <th>{t("common.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {cards.map((c) => (
                  <tr key={c.id}>
                    <td>{c.name}</td>
                    <td>{t(`mfg.card.kind.${c.kind}`)}</td>
                    <td>{accLabel(c.account_id)}</td>
                    <td>{c.is_active ? t("mfg.active") : t("mfg.inactive")}</td>
                    <td>
                      <div className="icon-actions">
                        <IconButton icon="edit" title={t("common.edit")} onClick={() => { setForm({ ...emptyCard(), ...c, products: c.products ?? [] }); setModal(true); }} />
                        <IconButton icon="delete" title={t("common.delete")} danger onClick={() => void del(c.id)} />
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>

      {modal && (
        <div className="modal-backdrop" onClick={() => setModal(false)}>
          <div className="card modal" style={{ maxWidth: 760 }} onClick={(e) => e.stopPropagation()}>
            <h2 className="modal-title">{form.id > 0 ? t("common.edit") : t("mfg.new_card")}</h2>
            <form onSubmit={(e) => void save(e)}>
              <div className="form-grid">
                <div className="field">
                  <label className="label">{t("mfg.card")} *</label>
                  <input className="input" required value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} />
                </div>
                <div className="field">
                  <label className="label">{t("mfg.kind")}</label>
                  <select className="input" value={form.kind} onChange={(e) => setForm({ ...form, kind: e.target.value, products: [] })}>
                    <option value="recipes">{t("mfg.card.kind.recipes")}</option>
                    <option value="actual">{t("mfg.card.kind.actual")}</option>
                  </select>
                </div>
                <div className="field">
                  <label className="label">{t("mfg.card.account")} *</label>
                  {accSelect(form.account_id, (v) => setForm({ ...form, account_id: v }))}
                </div>
                <div className="field">
                  <label className="label">{t("mfg.active")}</label>
                  <select className="input" value={form.is_active} onChange={(e) => setForm({ ...form, is_active: Number(e.target.value) })}>
                    <option value={1}>{t("mfg.active")}</option>
                    <option value={0}>{t("mfg.inactive")}</option>
                  </select>
                </div>
                {SLOTS.map((s) => (
                  <div className="field" key={s.key}>
                    <label className="label">{t(s.label)}{s.key === "mat_account_id" ? " *" : ""}</label>
                    {accSelect(form[s.key] as number, (v) => setForm({ ...form, [s.key]: v }))}
                  </div>
                ))}
              </div>
              <h3 className="section-title" style={{ marginTop: 16 }}>{t("mfg.products")}</h3>
              <table className="table">
                <thead>
                  <tr>
                    <th>{form.kind === "recipes" ? t("mfg.recipe") : t("mfg.output")}</th>
                    {form.kind === "actual" && <th className="num">{t("mfg.card.coefficient")}</th>}
                    <th />
                  </tr>
                </thead>
                <tbody>
                  {(form.products ?? []).map((p, i) => (
                    <tr key={i}>
                      <td>
                        {form.kind === "recipes" ? (
                          <select className="input" value={p.recipe_id} onChange={(e) => {
                            const products = (form.products ?? []).slice();
                            products[i] = { ...p, recipe_id: Number(e.target.value) };
                            setForm({ ...form, products });
                          }}>
                            <option value={0}>—</option>
                            {recipes.filter((r) => r.is_active !== 0).map((r) => (
                              <option key={r.id} value={r.id}>{r.code ? `${r.code} ` : ""}{r.name}</option>
                            ))}
                          </select>
                        ) : (
                          <select className="input" value={p.product_id} onChange={(e) => {
                            const products = (form.products ?? []).slice();
                            products[i] = { ...p, product_id: Number(e.target.value) };
                            setForm({ ...form, products });
                          }}>
                            <option value={0}>—</option>
                            {products.filter((x) => x.is_inventory).map((x) => (
                              <option key={x.id} value={x.id}>{x.code ? `${x.code} ` : ""}{x.name}</option>
                            ))}
                          </select>
                        )}
                      </td>
                      {form.kind === "actual" && (
                        <td>
                          <input className="input" value={p.coefficient} onChange={(e) => {
                            const products = (form.products ?? []).slice();
                            products[i] = { ...p, coefficient: e.target.value };
                            setForm({ ...form, products });
                          }} />
                        </td>
                      )}
                      <td>
                        <button type="button" className="btn btn-sm btn-danger" onClick={() => setForm({ ...form, products: (form.products ?? []).filter((_, j) => j !== i) })}>−</button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              <button type="button" className="btn btn-sm" onClick={() => setForm({ ...form, products: [...(form.products ?? []), { recipe_id: 0, product_id: 0, coefficient: "1" }] })}>
                + {t("mfg.add_line")}
              </button>
              <div className="form-actions">
                <button type="button" className="btn" onClick={() => setModal(false)}>{t("common.cancel")}</button>
                <button className="btn btn-primary" type="submit" disabled={saving}>{t("common.save")}</button>
              </div>
            </form>
          </div>
        </div>
      )}

      {ohModal && (
        <div className="modal-backdrop" onClick={() => setOhModal(false)}>
          <div className="card modal" style={{ maxWidth: 640 }} onClick={(e) => e.stopPropagation()}>
            <h2 className="modal-title">{t("mfg.overhead")}</h2>
            <form onSubmit={(e) => void saveOh(e)}>
              <div className="form-grid">
                <div className="field">
                  <label className="label">{t("mfg.overhead.accumulate")}</label>
                  {accSelect(oh.accumulate_account_id ?? 0, (v) => setOh({ ...oh, accumulate_account_id: v }))}
                </div>
                {SLOTS.map((s) => (
                  <div className="field" key={s.key}>
                    <label className="label">{t(s.label)}</label>
                    {accSelect((oh[s.key] as number) ?? 0, (v) => setOh({ ...oh, [s.key]: v }))}
                  </div>
                ))}
              </div>
              <div className="form-actions">
                <button type="button" className="btn" onClick={() => setOhModal(false)}>{t("common.cancel")}</button>
                <button className="btn btn-primary" type="submit" disabled={saving}>{t("common.save")}</button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}