# Щоденник Тома Реддла на reMarkable 2 — план

## Що знайдено

| Проєкт | Що робить | rM2? |
|---|---|---|
| [MaximeRivest/riddle](https://github.com/MaximeRivest/riddle) (Rust, MIT, ~2k ⭐) | Той самий «щоденник Реддла»: пишеш пером → чорнило «всотується» → відповідь LLM з'являється рукописом (шрифт Dancing Script, анімація штрихів) → зникає. Має пам'ять сторінок | **Ні.** Тільки Paper Pro (aarch64, 1620×2160, RGB565) |
| [MaximeRivest/quill](https://github.com/MaximeRivest/quill) | Takeover-режим: напряму керує e-ink через пропрієтарну `libqsgepaper.so` Paper Pro | Ні, і не портується |
| [MaximeRivest/remagic](https://github.com/MaximeRivest/remagic) | Інсталятор xovi + AppLoad | Ні («Not for the reMarkable 1 or 2») |
| [awwaiid/ghostwriter](https://github.com/awwaiid/ghostwriter) (Rust) | Стежить за написаним, відповідає через vision-LLM (Claude/OpenAI/Gemini) — малює штрихи віртуальним пером або друкує віртуальною клавіатурою прямо в нотатку | **Так**, є готовий бінарник `ghostwriter-rm2` |
| [asivery/rm-appload](https://github.com/asivery/rm-appload) + xovi | Лаунчер віконних застосунків (qtfb) | Так (32-bit ARM), потрібна прошивка ≥ 3.20 |

## Висновок

У Riddle є два режими відображення:
- **takeover** (через quill + пропрієтарну бібліотеку Paper Pro) — на rM2 неможливий;
- **windowed / qtfb** (через AppLoad) — чистий Rust без пропрієтарних залежностей → **його можна портувати на rM2**.

Прив'язка до Paper Pro в коді невелика (~4.2k рядків Rust загалом):
- `src/fb.rs`, `src/display.rs`, `src/touch.rs` — жорстко задані 1620×2160;
- `src/qtfb.rs` — формат `FBFMT_RMPP_RGB565` (на rM2 буде інший формат qtfb, 1404×1872);
- `src/pen.rs` — шукає пристрій з назвою «marker»; на rM2 це `Wacom I2C Digitizer`, з іншими діапазонами й повернутими осями;
- `src/power.rs` — кнопка живлення;
- збірка під `aarch64` → треба `armv7-unknown-linux-gnueabihf`.

## План

### Етап 0 — підготовка планшета (≈30 хв)
1. Дізнатися версію прошивки: Settings → General → About. Для xovi потрібна ≥ 3.20.
2. Синхронізувати нотатки з хмарою (бекап).
3. SSH на rM2 доступний **без** developer mode і без скидання: пароль root є в Settings → General → Help → About → Copyrights and licenses. USB: `ssh root@10.11.99.1`.
4. Поставити SSH-ключ, зробити бекап `/home/root/.local/share/remarkable/xochitl`.

### Етап 1 — швидкий прототип через ghostwriter (≈1 вечір)
Мета — побачити «магію» на rM2 вже сьогодні, без власного коду.
1. Завантажити `ghostwriter-rm2`, скопіювати на планшет.
2. Вказати API-ключ (Anthropic/OpenAI) і власний промпт у ролі Тома Реддла.
3. Перевірити: пишемо → тригер-жест → відповідь з'являється в нотатці.
Обмеження: немає зникання чорнила, відповідь лишається в нотатці, немає «рукописної» анімації як у Riddle.

### Етап 2 — порт Riddle на rM2 (основна робота)
1. Встановити xovi + AppLoad для rM2 (вручну або через [remarkable-xovi-installer](https://github.com/wowitsjack/remarkable-xovi-installer)).
2. Налаштувати крос-компіляцію: `rustup target add armv7-unknown-linux-gnueabihf` + `cross` (Docker).
3. Винести параметри пристрою (розмір екрана, формат пікселів, пристрій пера, осі/масштаб) в один модуль `device.rs` з профілями `rmpp` і `rm2`.
4. Підтримати формат qtfb для rM2 (перевірити в `rm-appload/src/qtfb/common.h`).
5. Пристрій пера: Wacom, тиск 0–4095, перетворення координат у пікселі екрана.
6. Зібрати віконну версію: `external.manifest.json` з `"qtfb": true`.
7. Тестування на пристрої: латентність чорнила, ефект зникання (на rM2 частковий refresh повільніший — можливо, треба підібрати режими оновлення та кроки згасання).

### Етап 3 — «оракул» і персона
- Бекенд: будь-який OpenAI-сумісний API (OpenAI, OpenRouter, Gemini) — вже є в Riddle. За бажанням додати нативний Anthropic API (Claude).
- Перекласти/адаптувати промпт Тома (`src/oracle.rs`) — щоб відповідав українською, якщо пишемо українською.
- Перевірити, як vision-модель читає український рукопис.
- Шрифт: Dancing Script не має кирилиці → потрібен рукописний шрифт з кирилицею (наприклад, Caveat / Marck Script, OFL).

### Етап 4 — шліфування
- Пам'ять сторінок, жести («?» — довідка, вихід з застосунку).
- Пакування в AppLoad-бандл, скрипт встановлення `install.sh`.
- (Опційно) відправити PR з підтримкою rM2 в upstream Riddle.

## Ризики
- Модифікація пристрою — тільки на свій ризик; завжди тримати робочий SSH. Якщо щось зависло: `ssh root@10.11.99.1 'systemctl restart xochitl'`.
- Оновлення прошивки можуть ламати xovi — вимкнути автооновлення на час експериментів.
- Сторінки надсилаються в обраний LLM-сервіс (картинка сторінки) — враховувати приватність.
- Потрібен Wi-Fi і платний API-ключ.

## Структура проєкту
```
remarkable-riddle/
├── PLAN.md          — цей план
└── upstream/        — референсні клони (riddle, ghostwriter), не в git
```

## Факти про пристрій (перевірено 2026-11-27)
- Модель: reMarkable 2.0, armv7l, ядро 5.4.70
- Прошивка: 3.28.0.172; xovi ще не встановлено
- Пристрої вводу: event0 = кнопка живлення (snvs-powerkey), event1 = перо (Wacom I2C Digitizer), event2 = сенсор (pt_mt)
- /home: вільно 6.0 ГБ; нотатки займають 214 МБ
- Бекап нотаток: backup/xochitl-2026-11-27.tar.gz (не в git)
- SSH по ключу: root@10.11.99.1

## Етап 1 — нотатки (2026-11-27)
- Релізний `ghostwriter-rm2` (v2025.09.27-01) на прошивці 3.28 робить зіпсовані знімки екрана: читає старий 16-бітний формат. Виправлення є лише в `main` (коміт dd48e60, квітень 2026).
- Збірка з `main` (826d050) у Docker `rust:1-bookworm` → `dl/ghostwriter/ghostwriter-rm2-main-826d050`. На планшеті це `/home/root/ghostwriter/ghostwriter`; старий реліз лежить там як `ghostwriter.release`.
- Буфер екрана на 3.28: мапінг одразу після /dev/fb0 у xochitl, зсув 2629632+8, 1404×1872 BGRA.
- На планшеті немає `pkill`. Зупинка: `ssh root@10.11.99.1 'kill $(pidof ghostwriter)'`.
- Подвійний тригер: дотики, накопичені під час обробки, дочитувались після очищення черги. Патч `device/ghostwriter-stale-trigger.patch`: пауза 1,5 с і повторне очищення. Розгорнуто як `dl/ghostwriter/ghostwriter-rm2-main-826d050-patched`.
- Тригер перенесено в правий нижній кут (`--trigger-corner LR`), бо в правому верхньому кнопка закриття нотатки, а зона 68×68 віртуальних px замала.
- Тест: модель читає український рукопис і відповідає українською як Том; на один цикл іде ~28 с.
- На rM2 автовибір пера через палітру (розрахований на Paper Pro) вибирає товстий розмитий інструмент → додано `--no-select-pen`: Том пише поточним пером.
- Модель: `gpt-6.2-sol` з `reasoning effort = xhigh` (через `DIARY_MODEL` / `DIARY_EFFORT` у `run-diary.sh`). Цей модельний ряд не дозволяє інструменти разом із reasoning у `/v1/chat/completions`, тому рушій OpenAI в ghostwriter переведено на `/v1/responses`, коли задано `OPENAI_REASONING_EFFORT`. Усі зміни ghostwriter — у `device/ghostwriter.patch`.
- Опис інструмента `draw_svg` вимагав шрифт Noto Sans → локальна копія `device/tool_draw_svg.json` з EB Garamond Italic (ghostwriter бере файл з поточної теки перед вбудованим).
- Промпт Тома переписано (`device/riddle.json`): 1943 рік, ввічливий маніпулятор, літературна українська без кальок, звертання на «ти», 1–3 речення з гачком. Відповідь з xhigh: 30–40 с на думання + ~25 с на малювання.
- Не надсилати ключ через busybox `wget` на планшеті: він не перевіряє TLS-сертифікат.
- Змінено на `gpt-6-luna`, effort `high` (спершу був `medium`), `service_tier=priority` (`DIARY_TIER`): відповідь моделі ~5 с проти ~9 с без priority і 30–40 с у gpt-6.2-sol xhigh.
- 2026-11-27: етап 1 працює від початку до кінця (luna-6 high priority): модель ~4 с, малювання ~32 с; відповідь доречна, тонким пером, одразу під текстом. Порада: ховати панель інструментів (⊙), бо випадковий дотик відкриває галерею, і на знімок потрапляє вона.

## Етап 2 — порт Riddle (2026-11-27)
- Код: `riddle/` (копія MaximeRivest/riddle@0d1a9fe + порт на rM2). Збірка: `riddle/build-rm2.sh` → `riddle/dist-rm2/riddle/`.
- На планшеті: xovi 0.3.3 + xovi-extensions v19 (qt-resource-rebuilder) + AppLoad 0.6.0 (суми SHA-512 звірені з vellum; AppLoad 0.6.0 сумісний з ОС 3.28–3.29). Hashtab побудовано для 3.28.0.172.
- xovi прив'язаний до кабелю (tethered): після перезавантаження планшет стартує стандартно; повернути xovi — `ssh root@10.11.99.1 /home/root/xovi/start`. Вимкнути — `/home/root/xovi/stock`.
- Riddle: `/home/root/xovi/exthome/appload/riddle/`, лог `/tmp/riddle.log`; ключ береться з `~/.openai.env`, налаштування в `oracle.env` (gpt-6.2-sol, low, priority, web search; до 2026-11-27 — gpt-6-luna high).
- Ghostwriter зупинено, щоб не конфліктував із Riddle.
- Автозапуск свідомо не налаштовано (рішення користувача): після перезавантаження `ssh root@10.11.99.1 /home/root/xovi/start`, потім AppLoad → The Diary.
- Очищення історії: написати в щоденнику «Забудь усе» / «Очисти пам'ять» (модель ставить `⟦forget⟧`, Riddle стирає всі сторінки) або `ssh root@10.11.99.1 /home/root/xovi/exthome/appload/riddle/riddle --forget`.
- Потрійне натискання кнопки живлення запускає xovi: встановлено xovi-tripletap v1.1.1 (з локальної копії репозиторію, `TRIGGER_ACTION=start`). Служба `xovi-tripletap` у `/etc/systemd/system`; після оновлення прошивки — `ssh root@10.11.99.1 /home/root/xovi-tripletap/enable.sh`; видалити — `/home/root/xovi-tripletap/uninstall.sh`.
- Малюнки: Том додає до відповіді `<svg>` (контурні лінії); Riddle промальовує їх тим самим пером під текстом (`riddle/src/sketch.rs`, usvg без тексту). `riddle --oracle-test PNG` друкує SVG для перевірки. `RIDDLE_OPENAI_MAX_TOKENS=12000`, щоб малюнок не обрізався.
- Пошук в інтернеті: `RIDDLE_OPENAI_WEB_SEARCH=on` переводить запит на OpenAI `/v1/responses` з вбудованим `web_search`. Том шукає лише фактичні питання (~7 с з пошуком, ~4 с без), посилання-цитати вирізаються перед малюванням. Попередній бінарник — `riddle.prev` поруч.
