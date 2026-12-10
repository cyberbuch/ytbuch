# API

Базов адрес: `http://127.0.0.1:8092`. От браузъра същите пътища минават през
`http://127.0.0.1:3020`.

Защитените пътища искат `Authorization: Bearer <token>`.
Грешката е `{"detail":"..."}`.
Списъците са `{"items","count","limit":50,"offset":0}`.

Публични са само `/health`, `/ready`, `/readyz` и шестте входни пътя:
`/v1/auth/token`, `/v1/auth/mfa`, `/v1/auth/register`,
`/v1/auth/forgot-password`, `/v1/auth/reset-password` и
`/v1/auth/registration-status`. Всичко друго под `/v1` иска валиден токен —
иначе `401`, дори непознат път.

`GET` под `/v1/`, за който няма маршрут, връща празен списък със статус 200.
Така копираните екрани не показват „Not Found“. `POST`, `PATCH`, `PUT` и
`DELETE` без маршрут са `404` с `{"detail":"Not Found"}`.

## Служебни

| Метод | Път | Отговор |
|-------|-----|---------|
| GET | `/health` | `{"status":"ok"}` |
| GET | `/ready`, `/readyz` | `{"status":"ok","database":"up"}`. При счупена връзка: 503 |

## Вход

| Метод | Път | Тяло / отговор |
|-------|-----|----------------|
| POST | `/v1/auth/token` | `{"sub"\|"email","password"}` → `access_token`, `token_type`, `sub`, `expires_in` |
| GET | `/v1/auth/registration-status` | `{"ok":1,"registration_enabled":0\|1}`. Липсващ ключ е `1` |
| POST | `/v1/auth/register` | име, email, парола, фирма, ЕИК. `201` с `company_id`. Роля `admin` |
| POST | `/v1/auth/forgot-password` | `{"email"}`. Винаги едно и също `message`, ако акаунтът съществува или не |
| POST | `/v1/auth/reset-password` | `{"token","password","password_confirmation"}`. Токенът важи 1 час и веднъж |
| GET | `/v1/me` | `sub`, `username`, `id`, `email`, `name`, `is_super_admin`, `role_id`, `totp_enabled`, `permissions` |
| POST | `/v1/auth/mfa` | `{"mfa_token","code"}` → същият token отговор. Кодът е TOTP или резервен. Пет грешни кода заключват 2FA за 15 минути — после `429` и за верен код |

Празно `email`/`sub` е `422` `email или sub е задължителен`.
Неактивен потребител е `403` `потребителят е неактивен`.
Потребителят за вход не се сменя. Имейлът е отделно поле. И двете влизат.

Регистрацията е включена, докато `auth.registration_enabled` не е `0` или `false`.
Спряна регистрация е `403` `Регистрацията е спряна.`
Имейл без `@` е `422` `валиден email е задължителен`.
Празно име е `422` `името е задължително`.
Парола под 8 символа е `422` `паролата трябва да е поне 8 символа`.
Различни пароли са `422` `паролите не съвпадат`.
Празно име на фирма е `422` `име на фирмата е задължително`.
Празен ЕИК е `422` `ЕИК е задължителен`.
Зает имейл е `422` `потребител с този email вече съществува`.
Зает ЕИК е `409` `фирма с този ЕИК вече съществува`.
Успехът е `201` `Регистрацията е успешна. Можете да влезете.` и `company_id`.
Името за вход започва равно на имейла. Активната фирма е новата.
Новата фирма не получава собствен сметкоплан и няма серия документи.

Празен email при забравена парола е `422` `Email е задължителен`.
Иначе отговорът е `200` `Ако съществува акаунт с този email, ще получите линк за възстановяване.`
Токенът се пази като SHA-256 в `password_reset_tokens` за 3600 секунди, дори без писмо.
Писмото тръгва само ако `app.url` не е празен, `smtp.enabled` не е `0`/`false` и `smtp.host` е зададен.
Темата е `Възстановяване на парола — ytbuch`. Линкът е `{app.url}/reset-password?token=...`.
Липсващ токен при смяна е `422` `Невалиден или липсващ токен`.
Непознат, използван или изтекъл токен е `422` `Невалиден или изтекъл токен. Заявете нов линк.`
Успехът е `200` `Паролата е променена. Можете да влезете.`

## Профил

Иска токен. `sub` в JWT е потребителското име.

| Метод | Път | Бележка |
|-------|-----|---------|
| PATCH | `/v1/me` | `{"name"}`. Празно име е `422` |
| POST | `/v1/me/password` | `current_password`, `new_password`. Под 8 символа е `422`. Грешна текуща е `401`. Връща и нов `access_token` — старият отпада |
| POST | `/v1/me/email` | `email`, `current_password`. Зает имейл е `409`. Новият хеш е argon2 на подадената парола. Връща и нов `access_token` |
| POST | `/v1/me/totp/start` | `secret`, `uri`, `qr_svg`, `recovery_codes`. Вече включена 2FA е `409` |
| POST | `/v1/me/totp/confirm` | `{"code"}`. Включва 2FA |
| POST | `/v1/me/totp/disable` | `password` и TOTP или резервен код. Триe кодовете |

QR е SVG картинка. Резервните кодове се показват само при старта. Файлът
`ytbuch-recovery-codes.txt` се сваля от браузъра. Всеки код е за едно ползване.

## Фирми

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/companies` | списък само на фирмите с достъп (супер администратор — всички) |
| POST | `/v1/companies` | 201, само супер администратор. Сее сметкоплана. В отговора има `saft_accounts_seeded` |
| GET | `/v1/companies/{id}` | 404 `фирмата не е намерена`, ако няма достъп |
| PATCH | `/v1/companies/{id}` | само подадените полета. Липсващо поле не се трие. `null` на низ го изчиства. Само с достъп |
| DELETE | `/v1/companies/{id}` | 204, само супер администратор. Триe само реда на фирмата |
| GET | `/v1/active-company` | фирмата на ключ `активна_фирма:<sub>`, или `{}` |
| PUT | `/v1/active-company` | `{"company_id":1}`. Само фирма с достъп, иначе 404 |
| GET | `/v1/dashboard` | суми от фактурите на активната фирма |
| GET, POST | `/v1/companies/{id}/users` | потребители на фирмата (супер администратор или админ на нея). POST добавя съществуващ или нов потребител с роля; отговорът включва списък `roles` за избора |
| PATCH, DELETE | `/v1/companies/{id}/users/{user_id}` | смяна на роля / премахване от фирмата. Собственият потребител не се маха |

Таблото връща `company_id` (активната фирма), `year`, `invoices_draft`,
`invoices_posted`, `receivables`, `payables`, `vat_output`, `vat_input`,
`revenue_ytd`, `expense_ytd`, `bank_total`, `recent` (до 5 фактури, по-новият
`id` е пръв). Сумите са низове с два знака. `bank_total` е винаги `"0.00"`.
Изходяща фактура влиза във вземанията, входяща — в задълженията, включително
черновите. Всичко е филтрирано по `company_id` на активната фирма.

Нова фирма по подразбиране: валута `EUR`, ДДС период `monthly`, метод на
запаси `WAC`, начало на годината месец `1`, държава `BG`.

## Настройки на фирма

`GET /v1/companies/{id}/settings`

Обект с `company`, `locations`, `beneficial_owners`, `ultimate_parents`,
`document_series`.

| Метод | Път | Бележка |
|-------|-----|---------|
| POST | `/v1/companies/{id}/locations` | 201. Задължително `name`. Тип `OFFICE`, `STORE`, `WAREHOUSE`, `BRANCH` или `OTHER` |
| PATCH | `/v1/company-locations/{id}` | частичен |
| DELETE | `/v1/company-locations/{id}` | 204 |
| POST | `/v1/companies/{id}/beneficial-owners` | 201. Задължителни `first_name_bg` и `last_name_bg` |
| PATCH | `/v1/beneficial-owners/{id}` | частичен |
| DELETE | `/v1/beneficial-owners/{id}` | 204 |
| POST | `/v1/companies/{id}/ultimate-parents` | 201. Задължително `name_bg` |
| PATCH | `/v1/ultimate-parents/{id}` | частичен |
| DELETE | `/v1/ultimate-parents/{id}` | 204 |
| POST | `/v1/companies/{id}/document-series` | 201. `document_types` е низ или списък. `next_number` се смята от изходящите фактури |
| PATCH | `/v1/document-series/{id}` | частичен. Смяна на типове, ширина или начало пресмята `next_number` наново |
| DELETE | `/v1/document-series/{id}` | 204 |

Тип, който влезе в една серия, се маха от другите серии на същата фирма.

## Сметки, контрагенти, стоки

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/accounts` | `id`, `number`, `name`, `saft_account_type`, `analytic_type`, подредени по номер |
| POST | `/v1/accounts` | 201. Задължителни `number` и `name`. Повтарящ се номер в същата фирма е `409` |
| GET | `/v1/accounts/{id}` | 404 `сметката не е намерена` |
| PATCH | `/v1/accounts/{id}` | само подадените полета |
| DELETE | `/v1/accounts/{id}` | 204 |
| POST | `/v1/accounts/seed-saft` | `{"created","skipped","total"}`. Съществуващ номер се пропуска |
| GET | `/v1/counterparts` | четене, с адресните полета от `counterpart_extra` |
| POST | `/v1/counterparts` | 201. Задължително `name`. `region` е `BG-01`…`BG-28` или празно |
| GET | `/v1/counterparts/{id}` | 404 `контрагентът не е намерен` |
| PATCH | `/v1/counterparts/{id}` | само подадените полета |
| DELETE | `/v1/counterparts/{id}` | 204. Триe и допълнителния адрес |
| GET | `/v1/products` | четене, включително `product_type`, `cn8_code`, `cn8_name`, `expense_account_id`, `auto_write_off` |
| POST | `/v1/products` | 201. Задължително `name`. Количеството и стойността започват от нула. Услуга нулира склада. Вид `10` попълва по подразбиране 302/706/601 |
| POST | `/v1/products/cn8-suggest` | предлага КН8, вид запас и SAF-T мерна единица по `name` и `description` |
| GET | `/v1/products/{id}` | 404 `стоката не е намерена` |
| PATCH | `/v1/products/{id}` | само подадените полета. Количеството и стойността остават текущите до следващото преизчисление |
| DELETE | `/v1/products/{id}` | 204. Трие и `product_extra`. Артикул в рецепта или производство е защитен: 422 |
| GET | `/v1/units` | мерни единици от каталога. По избор `search` |

Списъците връщат всички редове, без филтър по активна фирма.
Нов ред получава `company_id` на активната фирма, или `1`, ако няма такава.
`analytic_type` е `none`, `counterpart` или `product`.
`counterpart_type` е `customer`, `supplier` или `both`.

## Фактури и дневник

Списъкът с фактури е само за активната фирма. Дневникът още връща всички записи.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/invoices` | без редове. Има данъчна дата, месец, курс, отстъпка |
| POST | `/v1/invoices` | 201, чернова. Изходящ без номер взима следващия от серията. Входящ без номер е 422 |
| GET | `/v1/invoices/next-number` | `document_type`, `direction`. За `in` номерът е празен |
| GET | `/v1/invoices/{id}` | редове, контрагент и фирма. 404 `фактурата не е намерена` |
| PATCH | `/v1/invoices/{id}` | чернова. Осчетоводена е 409 |
| DELETE | `/v1/invoices/{id}` | 204. Ако е постната, маха и дневника |
| POST | `/v1/invoices/{id}/post` | 201, запис в дневника. Вече постната е 409. Проформата е 422. Затворен месец е 422 `периодът YYYY-MM е затворен` |
| POST | `/v1/invoices/bulk/post` | `{ids}` → `posted`, `failed`, `results` |
| POST | `/v1/invoices/bulk/unpost` | `unposted`, `failed`, `results` |
| POST | `/v1/invoices/bulk/delete` | `deleted`, `failed`, `results` |
| GET | `/v1/journal` | записи |
| GET | `/v1/journal/{id}` | плюс `lines` (`direction` е `debit` или `credit`; редът носи `currency`, `fx_quantity`, `fx_rate`). 404 `записът не е намерен` |

Продажба: Дт `411`, Кт приходната сметка на артикула, Кт `4532`.
Покупка: Дт складовата или разходната сметка на артикула, Дт `4531`, Кт `401`.
Кредитно `03`/`13`/`23`: същите страни, сумите с минус. Вече отрицателна сума не се обръща втори път.
Фактурата не пише себестойност. След поста, отпоста и триенето на постната фактура наличността се сглобява от документите.
Продажба без приходна сметка е 422 `артикулът {име} няма приходна сметка`.
Покупка без сметка е 422 `артикулът {име} няма сметка за покупка`. Ред без артикул е 422 `ред без артикул`.
Проверката за затворен месец е преди записа в дневника и ползва `accounting_month`.

## Печат и UBL

Печатът чете фактурата и не пише в дневника. Грешен `format` е 422 `format трябва да е pdf/docx/odt`.
Липсваща фактура е 404 `фактурата не е намерена`.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/invoices/{id}/print?format=pdf` | `pdf`, `docx` или `odt`. Празен format е pdf. `copy=1` е копие. Файлът е `{номер}_{вид}.{format}`, например `0000000001_invoice.pdf` |
| GET | `/v1/invoices/{id}/ubl` | UBL 2.1. Файлът е `ubl-invoice-{номер}.xml` или `ubl-credit-note-{номер}.xml` |
| GET | `/v1/internal-docs/{id}/print?format=pdf` | същите три формата. Файлът е `protokol-{номер}.{format}` |

Входящата фактура на печата слага фирмата като получател. В UBL фирмата остава доставчик, а контрагентът клиент.
Кредитното известие е `CreditNote` с код 381. Проформата е фактура с код 325. Валута различна от EUR и курс различен от 1 добавят `TaxCurrencyCode` EUR.

## SAF-T XML

Чете активната фирма и не пише в дневника. Схемата е BG_SAFT_Schema V1.0.1.
Празен или грешен `period` е 400 `period е задължителен (YYYY-MM-01)`.
Без активна фирма е 422 `няма активна фирма за експорт`. Липсващ ред на фирмата е 422 `няма фирма за експорт`.
Непознат `mode` става `monthly`. Файлът е `saft_{period}_{mode}.xml`, `application/xml; charset=utf-8`.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/saft/export?period=YYYY-MM-01&mode=monthly` | месец: сметкоплан, страни, данъци, продукти, дневник, фактури, плащания |
| GET | `/v1/saft/export?period=YYYY-MM-01&mode=annual` | годината на периода: ДМА и придобивания. Периодът в заглавката е 1–12 |
| GET | `/v1/saft/export?period=YYYY-MM-01&mode=ondemand` | видове движения, мерни единици, продукти, наличност, движения на стоки |
| GET | `/v1/saft/export?period=YYYY-MM-01&mode=ondemand&date_from=YYYY-MM-DD&date_to=YYYY-MM-DD` | при поискване с диапазон: движенията са само в него, наличностите са към деня преди from и към to |

Заглавката е версия `007`, област от каталога (`София` е `BG-22`), контакт на МОЛ, IBAN и `Ownership`.
Празно `is_part_of_group` става `1`. Ако майката е само българска, чуждите полета повтарят нейното име и държава `BG`.
Празни софтуерни полета стават `ytbuch` / `YTBUCH` / `1.0`.
`DefaultCurrencyCode` в схемата е само `EUR`. Експортът пише валутата на фирмата.

Месецът филтрира фактури и дневник по `YYYY-MM`. Проформата липсва. Черновата влиза.
Продажбите са кредит, покупките дебит. Сметката на продажба е `411` / `702`, на покупка `401` / `601`, освен ако фактурата сочи към запис в дневника.
ДДС 20 / 9 / 0 е `100211` / `100213` / `100214`. Основание при нулев ДДС е `100219`.
Ред в дневника с ДДС е `100211`, защото ставката не е на реда. Ред без ДДС е `000` / `000000`.
Клиентът е на сметка с префикс `411`, доставчикът на `401`. Идентификаторът е ЕИК, иначе `0`.
Продуктът в номенклатурата е с `Description` и стоков код `0`. Мярната единица има описание.
Плащанията са само осчетоводени банкови движения. Без такива `Payments` е с нула записа и XSD отказва, защото `Payment` е задължителен.

Годишният файл няма дневник и фактури. Активът е по сметка `204`, номер `FA-<id>` ако инвентарният е празен.
Доставчикът е „Неизвестен“. Амортизацията за периода е `0.00`, защото се пази само натрупаната.
Година без придобиване няма `AssetTransaction` и XSD отказва.

При поискване наличността е текущата, като начало и край. Няма дневник на складови движения, затова количествата са `0`.
Празен склад няма `PhysicalStockEntry`, а `StockMovement` липсва. И двете са задължителни в XSD.

Подаването за средни и малки фирми започва през 2028.

## Периоди

Няма ред за фирма: таблицата е една за всички, както в bagabuch. Липсващ месец е отворен.
Година под 2000 или празна става 2026. Отговорът е дванадесет месеца и поле `year`.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/accounting-periods?year=` | `items` с `year`, `month`, `status`, `closed_at`, `notes`. `id` има само ако редът е записан |
| POST | `/v1/accounting-periods/close` | `{year, month, notes, closed_at}`. Месец извън 1–12 е 422. Връща списъка за годината |
| POST | `/v1/accounting-periods/reopen` | `{year, month}`. Статус `open`, празни `closed_at` и `notes` |

## Приключвателни операции

Картата `closing_map` в `settings` на фирмата казва коя сметка/подсметка (префикс на номера)
към коя сметка се приключва: `[{"source": "602", "target": "612"}, {"source": "60", "target": "611"}]`.
При съвпадение печели най-дългият префикс. Без `closing_map` по подразбиране 60 → 611.
Салдата се вземат натрупано до края на месеца; целевите сметки не се приключват в същата операция.
Записът е `document_type = 'closing'`, номер `CLOSE-YYYY-MM`, дата — последният ден на месеца.
Повторен run за същия месец е 409; приключвателните записи могат да се трият от дневника.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/closing-operations/preview?year=&month=` | Редовете без запис: `lines` (`source_number`, `target_number`, `balance`), `total`, `count`, `entry_date`, `document_number`, `already_done` |
| POST | `/v1/closing-operations/run` | `{year, month}`. 422 ако периодът е затворен или няма салда; 409 ако вече е приключен. Записва статията и връща `entry_id` |

## Начални салда

Не се пишат в дневника. Януари на `fiscal_year` трябва да е отворен, иначе 422.
Салдото е или дебит, или кредит. Страната следва номера по НСС.
Аналитична сметка към контрагент или продукт иска съответния идентификатор.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/opening-balances?year=` | `items`, `count`, `fiscal_year`, `total_debit`, `total_credit`, `difference`. Сумите са низове |
| POST | `/v1/opening-balances` | 201 `{status, natural_side, account_kind}`. И двете нули или и двете суми е 422 |
| PATCH | `/v1/opening-balances/{id}` | частичен запис. 404 `Opening balance not found` |
| DELETE | `/v1/opening-balances/{id}` | 204 |

## ДДС

Дневникът е за активната фирма. Влизат записите с `vat_type` `sales` или `purchase` за периода.
Ако записът сочи фактура, ставките идват от нейните редове. Иначе 20%, или без ДДС при нулев данък.
Демо покупката в дневника се вижда и докато фактурата е чернова, защото източникът е дневникът.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/vat/registers?period=` | `period` е `YYYY-MM` или `YYYYMM`. Празен е 400. Пакетът има `purchases`, `sales`, `cells`, `due`, `refund` и `vies` (агрегирано по контрагент от ЕС) |
| GET | `/v1/vat/return` | същият отговор |
| GET | `/v1/vat/export?period=&type=` | `deklar`, `pokupki`, `prodagbi`, `vies` са Windows-1251. `zip` е `PPDDS_YYYYMM.zip` без компресия |
| PUT | `/v1/vat/manual?period=` | ръчни клетки `cell_33` (коефициент 0–1), `cell_70`, `cell_71`, `cell_80`, `cell_81`, `cell_82` (суми). Връща пълния пакет |
| GET | `/v1/vat-exemptions?search=` | каталог VATEX. `items` и `count` |

`DEKLAR.TXT`, `POKUPKI.TXT`, `PRODAGBI.TXT` и `VIES_YYYYMM.TXT` са фиксирана
ширина, CRLF, Windows-1251 — проверени позиционно спрямо примерните подавания
на НАП в `secret/VAT/vat-2026` и `secret/vies`. Клетките 33/70/71/80/81/82 в
`DEKLAR.TXT` идват от `vat_manual`. VIES агрегира ВОД (к3), тристранни (к4) и
услуги по чл. 21, ал. 2 (к5) по контрагент от друга държава членка.

Клетките са `01-01` … `01-82` като низ. `due` е клетка 01-50, `refund` е 01-60.

## Банки, ДМА, склад, производство, дивиденти

Сумите в отговора са низове. Затворен месец е 422 `периодът YYYY-MM е затворен`.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET, POST | `/v1/bank-accounts` | създаването е 201. Повторен IBAN в същата фирма е 409 |
| PATCH, DELETE | `/v1/bank-accounts/{id}` | триенето е 204 |
| GET | `/v1/bank-transactions` | филтър `bank_account_id` и `status` (`new`, `booked`, `allocated`) |
| POST | `/v1/bank-transactions/preview` | `{bank_account_id, file_content}` → формат, брой, дубликати |
| POST | `/v1/bank-transactions/import` | `{imported, journal_count}`. CSV и MT940. Непознат файл е 422 |
| POST | `/v1/bank-transactions/{id}/book` | ръчно осчетоводяване |
| POST | `/v1/bank-transactions/{id}/reallocate` | `{account_id}` сменя буферния ред |
| DELETE | `/v1/bank-transactions/{id}` | 204, трие и дневника |
| GET | `/v1/bank-matching-rules` | правила за банкови транзакции, по приоритет |
| POST | `/v1/bank-matching-rules` | `{name, keywords, direction, priority, is_active, account_id, counterpart_id?}` |
| PATCH | `/v1/bank-matching-rules/{id}` | редакция на правило |
| DELETE | `/v1/bank-matching-rules/{id}` | 204 |
| POST | `/v1/bank-matching-rules/defaults` | `{created}` — шаблони (POS, ATM, такси, преводи, аванси) |
| POST | `/v1/bank-transactions/auto-allocate` | `{matched, unmatched, errors, counterpart_hits, details}` |
| GET, POST | `/v1/fixed-asset-categories` | категориите са общи |
| PATCH, DELETE | `/v1/fixed-asset-categories/{id}` | |
| GET, POST | `/v1/fixed-assets` | активът е на активната фирма |
| PATCH, DELETE | `/v1/fixed-assets/{id}` | триенето маха и събитията, 204 |
| POST | `/v1/fixed-assets/depreciation/preview` | `{items, total_amount}`. Активен и неконсервиран, включително нулева вноска |
| POST | `/v1/fixed-assets/depreciation/post` | 201, един запис Дт 603 / Кт 241. Липсваща сметка е 422 |
| POST | `/v1/fixed-assets/{id}/revalue` | `{event_date, reason, new_value}` |
| POST | `/v1/fixed-assets/{id}/move` | `{event_date, reason, location_id}` |
| POST | `/v1/fixed-assets/{id}/conserve` | и `/end-conserve` |
| POST | `/v1/fixed-assets/{id}/dispose` | `write_off` → `disposed`, `sale` → `sold` |
| GET | `/v1/fixed-assets/{id}/events` | `items` |
| GET | `/v1/inventory/at-location?location_id=` | складови артикули с остатък в обекта |
| GET | `/v1/internal-docs/next-number` | `{number}` с 10 знака |
| GET, POST | `/v1/internal-docs` | поне един ред `product` или `fixed_asset` |
| GET, PATCH, DELETE | `/v1/internal-docs/{id}` | потвърден протокол не се трие, 409 |
| POST | `/v1/internal-docs/{id}/confirm` | мести ДМА веднага. Количеството на артикул се мести при преизчислението. Повторен е 409 |
| GET | `/v1/internal-docs/{id}/print?format=pdf` | PDF, DOCX или ODT. Грешен format е 422 |
| GET, POST | `/v1/recipes` | име и изходен артикул са задължителни. `kind`: `production` (по подразбиране), `kit_goods`, `kit_production` — изходът и съставките трябва да имат правило от съответния вид (стоково/материално/производствено). Една активна рецепта на продукт; дублирана съставка и самосъставка са 422 |
| GET, PATCH, DELETE | `/v1/recipes/{id}` | PATCH с `lines` подменя редовете; смяна на `kind` без `lines` изчиства съставките. Активиране при друга активна рецепта за продукта е 422 |
| POST | `/v1/recipes/{id}/copy` | ново неактивно копие със същите редове, име „… (копие)“. 201 |
| GET, POST | `/v1/production-orders` | номер `ПР-{id}`. `products: [{recipe_id, quantity}]` — няколко продукта в едно пускане (един вид рецепти); legacy `recipe_id`+`quantity` също се приема. Редовете са скалирани от рецептата на всяка група и носят `order_product_id`, `recipe_quantity` (нормата), `removed` и `added`. `kind` се наследява от рецептата. `writeoff_account_id` по избор заменя разходната сметка от материалното правило; датата не може да е преди стартовия месец на фирмата |
| GET, PATCH, DELETE | `/v1/production-orders/{id}` | PATCH е само за чернова: `products` (смяна на количество връща нормите на групата; нова група; изпусната група се трие) и `lines` с корекции (`id`, `order_product_id`, `product_id`, `quantity`, `removed`). Нов артикул без `id` се добавя извън рецептата в своята група. Ред от рецептата не се изтрива — маркира се `removed=1`. Поне един активен ред на продукт; дублиран артикул в група е 422. Завършена поръчка не се трие, 422 |
| GET | `/v1/production-orders/{id}/preview` | преглед без запис: редове с `need`, `available`, `missing`, `unit_cost`, `amount` и `sources` (по складове при зададен `settings.location_priority`) към датата, `groups` (себестойност и единична по продукт), `total_cost`, `shortage`, `entries` (очаквана контировка) и `entries_note` при липсващо правило |
| POST | `/v1/production-orders/{id}/confirm` | маркира поръчката завършена и преизчислява. Бъдеща дата е 422. Недостигът спира: 422 `недостиг на {име}: липсват {к-во}`. Производство: Дт разходната сметка на материала (напр. 60101) / Кт складовата на материала, Дт междинната (611) / Кт разходната сметка и Дт складовата на продукцията / Кт междинната (само материалите); съставка с производствено правило (полуфабрикат) е директна статия между складовете. Комплектоване: само директни статии между складовете, без 601/611. Махнатите редове не се изписват. Без правило е 422. Повторен е 409 |
| GET, POST | `/v1/mfg-cards` | месечни производствени карти: `kind` `recipes`/`actual`, сметка за производство + преки разходи по икономически елементи (601 задължителна), продукти (рецепти или продукт+коефициент). Една сметка само в една активна карта и не може да е общ разход |
| GET, PATCH, DELETE | `/v1/mfg-cards/{id}` | карта в активен месечен запис не се трие; рецепта в активна карта не се деактивира/трие |
| GET, PUT | `/v1/mfg-overhead` | общи производствени разходи за фирмата (7 сметки + по избор сметка за акумулиране); сметките не може да са преки на активна карта |
| GET, POST | `/v1/mfg-monthly` | POST `{month}` създава чернова с активните карти, продуктите им и закачените производства по рецепти от месеца. Един запис на месец (409 при повторен) |
| GET, PATCH, DELETE | `/v1/mfg-monthly/{id}` | PATCH `data` (количества, незавършено %/сума, дялове %, ръчни суми за actual); трие се само чернова |
| GET | `/v1/mfg-monthly/{id}/preview` | „Сметката на месеца“ по карти: материали + преки + общи + начално незавършено − крайно = към продукцията; разпределение по материали (рецепти) или количество×коефициент/ръчно (actual); очаквана контировка |
| POST | `/v1/mfg-monthly/{id}/run` | осчетоводява един документ `МЕСПР-мм.гггг` на последния ден на месеца; кредитно салдо по разходна сметка или незавършено извън базата спират (422) |
| POST | `/v1/mfg-monthly/{id}/unpost` | разосчетоводява документа и връща черновата (само при отворен месец) |
| POST | `/v1/production-orders/{id}/copy` | нова чернова със същите продукти и количества, днешна дата, без корекции. 201 |
| POST | `/v1/production-orders/{id}/unpost` | завършена поръчка → чернова + преизчисление. Само при отключен месец и без приключени разходи/изписани запаси за този или по-късен месец (422) |
| GET | `/v1/production-orders/{id}/print?format=pdf` | протокол за производство/комплектоване: фирма с ЕИК, продукти, материали, корекции, съставил/управител. format pdf/docx/odt |
| GET, POST | `/v1/production-orders/{id}/files` | прикачени файлове (PDF/JPG/PNG/Excel/Word до 50 MB); POST `{name, data(base64)}`; дублирано име е 422 |
| GET, DELETE | `/v1/production-orders/{id}/files/{fid}` | сваляне (attachment) и триене на файл |
| GET, POST | `/v1/stock/rules` | право `companies`. Вид `goods`, `production` или `material`. Складова и насрещна сметка са задължителни. Междинна само за продукция, иначе `0`. Създаването е 201. Непознат вид е 422 `видът е goods, production или material` |
| DELETE | `/v1/stock/rules/{id}` | 204. Чуждо или липсващо правило е 404 `правилото не е намерено` |
| POST | `/v1/stock/rebuild` | `{until?}`. Празно или `9999-12-31` стига до по-късната от днешната дата (UTC) и последната дата на документ. Отговор `{warnings, balances}`. Право `stock` |
| GET | `/v1/closing-steps?year=&month=` | стъпките на месечното приключване: 1 протоколи по чл.117, 2 OSS отчети и деклариране, 3 амортизации, 4–5 бъдещи периоди, 6 месечно производство, 7 изписване на запаси, 8 приключване на разходи; статус done/pending + ref на документа; `unissued_117` е броят неиздадени протоколи по чл.117 за месеца |
| GET | `/v1/oss/status` | OSS режим в Съюза: `enabled` (от `settings.oss_enabled` на фирмата), `account_id` (4534 „ДДС по OSS режим“), `counterpart_id` („Население“), `document_type` 81 и `missing` — какво липсва. При включване от `PATCH /v1/companies/{id}` сметката и контрагентът се създават автоматично |
| GET | `/v1/oss/countries` | държави от ЕС за OSS: код, име, валута, стандартна/намалена ставка (предложение, редактируемо), `goods_only` за Северна Ирландия |
| POST, PATCH | `/v1/invoices` (OSS полета) | `oss_country`, `oss_supply_kind` (goods/services), `oss_rate_kind` (standard/reduced), `oss_quarter` (коригирано тримесечие, напр. `2031-Q4`). Изисква включен OSS режим и посока продажба; държавата от ЕС; услуги за Северна Ирландия са забранени; ставката на реда е чуждата (положителна). ДДС отива по 4534, фактурата не влиза отделно в дневника, а основата ѝ влиза в месечното деклариране вид 81. Кредитните известия се записват с минус (червено сторно) |
| GET, POST, DELETE | `/v1/oss/returns` | тримесечна OSS справка-декларация (чл.159 ЗДДС): GET `?year=&quarter=` → `{current, saved, stale, submitted, deadline}`; POST `{year, quarter}` „Изготви“ замразява числата (части 2А услуги, 2Б стоки, 3 корекции, 4 салда по държави, 5 общо за плащане = сборът на положителните салда); DELETE трие неизпратена. Курсове: за тримесечието — последният му ден, за корекции — краят на коригираното тримесечие |
| GET | `/v1/oss/deliveries?from=&to=&group=&country=&supply=&rate_kind=&source=&corrections=` | справка „OSS доставки“ (регистър по чл.159г ЗДДС): редове група × валута с основа/ДДС във валута и EUR, среднопретеглен курс, карти (ДДС, по източник, по валута), тримесечия, ДДС по 4534 по държави, движение по 4534 и предупреждения. `group`: country (по подразбиране), country_kind_rate, month, document, line; `source`: all/reports/invoices; `corrections`: with/without/only |
| GET | `/v1/reports?kind=oss_deliveries&from=&to=` | същата справка като report kind (PDF през `/v1/reports/export`); XLSX е с 3 листа — „OSS доставки“, „Справки-декларации“, „ДДС по държави“ |
| GET | `/v1/oss/returns/list?year=` | четирите тримесечия: статус (none/final/submitted), stale, сума за плащане, срок, дата на подаване и вх. № |
| POST | `/v1/oss/returns/submit` | `{year, quarter, submitted_at?, incoming_number?}` — отбелязва като подадена; 422 при stale |
| POST | `/v1/oss/returns/unsubmit` | `{year, quarter}` — отменя подаването |
| GET | `/v1/oss/returns/print?year=&quarter=&format=pdf` | PDF на справката; без замразени актуални числа носи надпис „НЕОКОНЧАТЕЛНА“ |
| GET, POST, DELETE | `/v1/oss/declarations` | месечно деклариране на OSS в дневника за продажбите: GET `?month=` → `{enabled, expected_base, drafts, declaration, declared_base, matches}`; POST `{month}` създава документ вид 81 (дата последния ден, контрагент „Население“, без счетоводна статия, номер от серията за 81); DELETE `?month=` го трие. 422 при чернови, 409 при вече деклариран месец. Докато е деклариран, OSS отчетите за месеца са заключени |
| GET, POST | `/v1/oss/reports` | OSS отчети (чл.119, ал.5 ЗДДС). GET `?month=`; POST `{report_date, lines[], counterpart_id?, correction_of?, correction_number/date/period?}` → чернова. Изисква включен OSS режим (422). Номер `OSS-дд.мм.гггг`, втори за деня `/2` |
| GET, PATCH, DELETE | `/v1/oss/reports/{id}` | показва редовете и обобщението; PATCH е само за чернова; DELETE трие и контировката |
| GET | `/v1/oss/reports/{id}/preview` | проверка „всичко или нищо“: `errors` по ред, обобщение по държава/вид/ставка и по валути, сборове. Сметката е 701/702/703/706/709; държавата от ЕС; ставка > 0; курс > 0 (авто от exchange_rates за датата на доставка) |
| POST | `/v1/oss/reports/{id}/create` | създава отчета: Дт 411 / Кт 70x / Кт 4534 в EUR; 422 при грешки от прегледа, 409 при вече създаден |
| POST | `/v1/oss/reports/{id}/copy` | копие като чернова с днешна дата |
| GET | `/v1/oss/reports/{id}/print?format=pdf\|docx\|odt` | PDF/DOCX/ODT на отчета с редовете, обобщението и сборовете |
| GET | `/v1/vat/margin?month=` | преглед на маржа по стока: покупна/продажна цена, марж, основа, ДДС, блокове и бележки, издадени протоколи, `unissued_117`, stale |
| POST | `/v1/vat/margin` | `{month}` — създава протокол чл.90 ППЗДДС (+ отделен за корекции) с номер от номерацията на протоколите (09) и прикача генерираните PDF-и към контировката; при само износ документът е без контировъчни редове, но влиза в дневника за продажбите; месец само с нулеви/отрицателни маржове не създава протокол и не спира приключването; „всичко или нищо“ при блокове; 422 при неиздадени протоколи по чл.117 за месеца; 409 при съществуващ |
| DELETE | `/v1/vat/margin?month=` | изтрива протоколите, контировките и прикачените им PDF-и за месеца (само отключен месец) |
| GET, POST | `/v1/journal/{id}/files` | прикачени файлове към запис в дневника (PDF/JPG/PNG/Excel/Word до 50 MB); POST `{name, data(base64)}`. Към протокол по маржа (`margin_protocol`) не се качва — 422 |
| GET, DELETE | `/v1/journal/{id}/files/{fid}` | сваляне (attachment) и триене. PDF-ите на протокола по маржа не се трият ръчно — 422 |
| GET | `/v1/vat/margin/print?month=&doc=protocol\|report&kind=deliveries\|corrections` | PDF протокол по чл.90 ППЗДДС или отчет по чл.120, ал.1 ЗДДС |
| POST | `/v1/mfg-monthly/skip` | `{month}` — маркира „без производство за месеца“ (стъпка 6 изпълнена без пускане). 409 при съществуващ запис |
| POST | `/v1/stock/writeoff` | `{month}` като `YYYY-MM` или `{until}` като `YYYY-MM-DD`, не и двете. 422 `подайте или месец, или дата`. Без правила е 422 `няма правила за склада — добавете ги в настройки, таб Склад`. Затворен месец спира преди преизчислението. **Стъпка 6 трябва да е изпълнена за месеца** (произведен или skip), иначе 422. Към дата минава месеците от началото на фискалната година, най-много 24. Отговор `{months, entries, amount, warnings}` |
| GET | `/v1/stock/report` | `from`, `to`, по избор `location_id`. Чете движенията и не пише в склада. Невалидна дата се чете като пълен период |
| GET, POST | `/v1/material-issues` | номер `МИ-{id}`, статус `draft`. Списъкът е с пагинация и без редове. Създаването иска редове и е 201 |
| GET, PATCH, DELETE | `/v1/material-issues/{id}` | показва редовете. Потвърден документ е 409 `потвърден документ не се променя`. Триенето е само на чернова, 204 |
| POST | `/v1/material-issues/{id}/confirm` | иска обект и отворен период. Сметките са материално правило. Себестойността идва от преизчислението. Отговорът носи `warnings` |
| POST | `/v1/material-issues/{id}/unpost` | връща чернова, трие дневника и преизчислява |
| GET, POST | `/v1/dividend-distributions` | `{items, count, owners, currency}`. Данък по подразбиране 5%. Създаването е 201 и връща `dividends` |
| GET, PATCH, DELETE | `/v1/dividend-distributions/{id}` | трие се само чернова, 204 |
| POST | `/v1/dividends/{id}/pay` | `{is_paid, payment_date}`. Чернова на разпределението е 422. Няма запис в дневника |

Преизчисление, което записва, маха стари редове за себестойност от постната фактура `01` или `11` и пази Дт `411`, кредита на прихода и Кт `4532`. ДДС дневникът продължава да чете редовете на фактурата, когато `document_id` е зададен.

## Справки

Източникът е дневникът на активната фирма и началните салда за годината на `from`.
Движение преди `from`, но след 1 януари, влиза в началното салдо. Крайното е начално плюс оборот, без нетиране.
Сумите са низове с два знака. Контрагентът се филтрира по записа в дневника.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/reports` | `kind`, `from`, `to`. По избор `account`, `counterpart_id` и за склада `location_id` |
| GET | `/v1/reports/export` | същите параметри и `format` `pdf`, `xlsx` или `ods`. `bg=1` дава български формат на числата (1 200,00); без него са в международен (1200.00) |

`kind`: `trial_balance`, `general_ledger`, `correspondence_ledger`, `chronological`, `counterpart_trial`, `counterpart_chrono`, `balance_sheet`, `income_statement`, `cash_flow`, `equity`, `stock`.
`stock` е приход, разход и наличности за периода. Файлът е `sklad-{from}-{to}.{format}`. Справката не преизчислява складовата карта.
Празен `kind` е оборотна. Непознат е `400` `непознат kind`.
Липсващи или обърнати дати са `400`. За справка по контрагент без `counterpart_id` е `400`.
Грешен `format` е `400` `format трябва да е pdf, xlsx или ods`.

Оборотната връща `rows` и `totals`. Главната книга връща `accounts` с `transactions`.
Кореспонденциите връщат `debit_lead` и `credit_lead`. Хронологията връща `rows` и `totals`.
Отчетът връща `rows` със `code`, `kind`, `name`, `current`, `prior`. `prior` е `0.00`.
Празни формули дават нула по редовете. Сбор без формула събира преките редове. Стандартните формули се зареждат от настройките.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/fs/lines` | без `statement`: четирите бланки. Иначе редовете на бланката |
| GET | `/v1/fs/formulas?statement=` | формулите на активната фирма |
| PUT | `/v1/fs/formulas` | `{statement, line_code, formula}`. Непозната статия или счупена формула е `422` |
| POST | `/v1/fs/formulas/defaults` | `{statement}`. Ако вече има формули, `422` |
| POST | `/v1/fs/formulas/clear` | `{statement}` трие формулите на бланката |
| POST | `/v1/fs/formulas/validate` | `{formula}` → `ok`, `error`, `tokens` |

## Номенклатури

`GET /v1/saft/nomenclatures`

- без `kind`: `{"kinds":[{"id","name"}, ...], "count":11}`
- с `kind` и по избор `search`: `{"kind","items","count"}`
- непознат `kind`: `400` `непозната номенклатура (kind)`

Търсенето е подниз, без значение на малки и големи букви, върху целия ред
от каталога. Полетата по вид са в [saft.md](saft.md).

## Глобални настройки

Ключовете са в `settings`. JSON ползва `key`, колоната е `setting_key`.
`PUT` пише само подадените ключове и не трие `активна_фирма:<sub>`.

| Метод | Път | Бележка |
|-------|-----|---------|
| GET | `/v1/system-settings` | `{key,value}`, сортирани по ключ. `smtp.password` и `s3.secret_key` идват с маска `••••••••`, а `auth.jwt_secret` изобщо не се връща |
| PUT | `/v1/system-settings` | `{"items":[{"key","value"}]}`. Низ, число, булев или `null`. Друг тип е `422`. Маска или празно оставя тайната както е |
| POST | `/v1/system-settings/smtp-test` | `{"to"}`. Успех `{"message":"Имейлът е изпратен"}` |
| GET | `/v1/system-settings/db-check` | проверка на интегритета: `ok`, `duration_ms`, `checks[{id,ok,detail}]`, `tables[{name,rows}]` |
| POST | `/v1/system-settings/s3-test` | `list` с `max_keys` 1. Успех `{"message":"Връзката с S3 е успешна. Bucket: …"}` |
| POST | `/v1/system-settings/s3-backup` | качва gzip. `message`, `filename`, `s3_key`, `size`, `tables` |
| GET | `/v1/system-settings/s3-backups` | обекти, чието име съдържа `ytbuch_backup` |
| POST | `/v1/system-settings/s3-delete` | `{"s3_key"}`. Ключ без `ytbuch_backup` е `400` |

Празен SMTP host е `400` `SMTP host е задължителен`. Празен получател е `422`
`Получател е задължителен`. Порт `465` е implicit TLS, иначе STARTTLS, ако
`smtp.use_tls` не е `0` или `false`. Подразбиране: порт `587`, име `ytbuch`.

Празен bucket е `422` `S3 bucket е задължителен`. Празен ключ е `400`
`Невалидни credentials`. Регионът по подразбиране е `us-east-1`, префиксът
`backups/`. Клиентът е path-style и приема свой endpoint. Checksum се смята
само когато магазинът го иска, за да минават MinIO и Backblaze B2.

Бекъпът чете познатите таблици и пише `INSERT`. Името е
`ytbuch_backup_ГГГГММДД_ЧЧММСС.sql.gz`. Няма SQL транзакция и няма COPY.

## Потребители, роли, курсове, VIES, сканиране

Глобалните потребители и роли са само за супер администратор. Правата за работа
във фирма идват от ролята в `user_companies` (вж. `/v1/companies/{id}/users`).

| Метод | Път | Бележка |
|-------|-----|---------|
| GET, POST | `/v1/users` | списък и създаване, само супер администратор. Паролата е поне 8 знака |
| PATCH, DELETE | `/v1/users/{id}` | частичен PATCH. Смяна на имейл иска нова парола |
| GET, POST | `/v1/roles` | `permissions` е списък от низове, само супер администратор. Проверява ги `gate.rs` по маршрут; без право е `403` |
| PATCH, DELETE | `/v1/roles/{id}` | само супер администратор |
| GET | `/v1/exchange-rates` | `date`, `base`, `items`. Без дата е последният ден |
| GET | `/v1/exchange-rates/rate` | `currency`, `date`. Липсващ ден е най-близкият по-ранен |
| GET | `/v1/exchange-rates/cross` | `from`, `to`, `date` → единици `to` за 1 `from`, през EUR, as-of. `{from,to,rate,rate_date,requested_date,base}` |
| POST | `/v1/exchange-rates/import` | `{"mode":"daily"\|"history"}` |
| GET | `/v1/counterparts/vies-lookup` | `vat`. ЕС ДДС номер |
| POST | `/v1/counterparts/vies` | `vat_number`, `counterpart_type`. Създава контрагент |
| POST | `/v1/addresses/parse` | `address`. Mistral или локално разбиване |
| GET, POST | `/v1/saft/movement-mappings` | `kind=stock\|asset\|cash` |
| POST | `/v1/saft/movement-mappings/defaults` | отказва, ако за вида вече има редове |
| PATCH, DELETE | `/v1/saft/movement-mappings/{id}` | |
| POST | `/v1/scans/ubl` | UBL → чернова. Не записва фактура. За фирма без ДДС регистрация включва ДДС в стойността на артикулите (0% ДДС) |
| POST | `/v1/scans/extract` | OCR. Без Mistral ключ е `422`. По подразбиране сканира само 1-ва страница (`multipage=true` сканира всички страници и игнорира копия, гаранционни карти и протоколи). За фирма без ДДС регистрация разпределя ДДС в артикулите без разлика от закръгляне |
| GET, POST | `/v1/product-name-mappings` | `counterpart_id` и `items` |
