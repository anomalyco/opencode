# Paper: Modellabhängige Compaction-Schwellen

Stand 2026-12-24 · Paper über Problem, Denkweg, Umsetzung und deren Begründung
Implementation: `publish/compaction-thresholds` · Bedienung: `README.md`, `INSTRUCTIONS.md`

## 1 · Das eigentliche Problem

Compaction ist kein Speicherproblem, sondern ein **Ökonomie- und Qualitätsproblem**. OpenCode hatte dafür genau eine Steuerung: `buffer`, also wie viel Reserve unter dem Kontextfenster freizuhalten ist. Der Auslöser war damit immer `Fenster − Reserve` – bei 250k und bei 4 Mio. Token dieselbe relative Auslastung.

Drei Größen wurden dabei verwechselt, obwohl sie verschieden sind:

| Größe | Bedeutung | Wer darf sie verändern? |
|---|---|---|
| Technisches Eingabelimit | Was der Provider überhaupt akzeptiert | niemand (Property des Modells) |
| Overflow-Schutz `B` | Was den Request vor dem Abbruch bewahrt | `buffer`, aber nie nach oben |
| Kosten-/Qualitäts-Schwelle `T` | Wann Zusammenfassen ökonomisch sinnvoll ist | wir, pro Modell oder Klasse |

Ein 250k model benötigt beim agentischen laufen fast seine gesamten context und im mittel 140k pro inference ist ökonomisch vertretbar. Bei einem 4M-Modell würden die selben einstellungen zu max 3,2M Token je inference verursachen und ist damit weit  davon entfernt noch ökonomisch zu laufen. Und eine feste Tokenzahl pro Modell skaliert nicht mit einem Katalog, der sich wöchentlich ändert.

## 2 · Der Denkweg

Die naheliegende Idee „einfach `buffer` pro Modell setzen" wurde verworfen, weil `buffer` zwei Dinge gleichzeitig tut: Es verschiebt den Request-Deckel *und* die Zusammenfassungsplanung. Wer die Reserve vergrößert, um früher zu kompaktieren, beschneidet zugleich die maximale Anfrage – genau das Gegenteil dessen, was ein großes Fenster leisten soll.

Die zweite Idee „eine globale Prozentzahl" scheitert an der Spreizung der Fenster: 80 % bei 250k (200k) und 80 % bei 4M (3,2M) sind zwei völlig unterschiedliche Betriebspunkte.

Daraus entstand die Trennung, die das gesamte Design trägt:

> **Der Schutz bleibt, die Auslösung wird früher.** `E = min(B, T)`.

Das ist asymmetrisch und bewusst: `T` darf `B` **nie** erhöhen. Damit ist die Änderung unwiderstandsfähig gegen Fehlkonfiguration in Richtung „zu spät" – sie kann höchstens zu früh kompaktieren. Ein unbekanntes Fenster bleibt exakt beim alten Overflow-only-Verhalten (`E = B`), weil eine Prozentregel ohne Fenster keine Bedeutung hat.

Die zweite Entscheidung war **Klassen statt Modellnamen**. Modelle clustern real bei 250–264k, 500–520k, ~1M und Multi-Millionen. Vier Klassengrenzen (300k/600k/1,3M/5M mit 80 %/50 %/30 %/12 %) decken diese Cluster ab, ohne eine Datenbank von Modell-Sonderfällen zu pflegen. Ein neues Modell ist vom ersten Tag an vernünftig konfiguriert.

Die dritte Entscheidung war **eine einzige Prioritätskette** statt drei konkurrierender Regeln: Absolute Token-Schwelle > Modell-Prozent > Klasse > reiner Buffer. Jede Ebene kann die darunterliegende ersetzen, aber nie erweitern.

## 3 · Warum die Umsetzung sauber ist

1. **Ein einziger Auflösepunkt.** `triggerCeiling`, `thresholdTokens` und `shareTokens` in `compaction.ts` sind die einzige Stelle, die `T` berechnet. Sowohl die Auto-Entscheidung (`due`) als auch die Hintergrundvorbereitung rufen denselben Wert ab – kein Auseinanderlaufen von „wann auslösen" und „wann vorbereiten".
2. **Keine zweite Vererbung.** `compactionThreshold` und `compactionThresholdPercent` stehen direkt neben `compaction` in `Provider.Settings` und werden in `Model.Settings` aufgenommen. Die bestehende Merge-Kette (Provider → Modell → overlay) erledigt die Hierarchie; es gibt kein neues Lookup und keine neue State-Tabelle.
3. **Lokale Policy bleibt lokal.** Beide Felder sind in `Provider.Settings` namentlich deklariert. `nativeSettings` entfernt deklarierte Schlüssel vor dem Request, sodass kein einzige Steuerungszahl an die Inferenz-API gesendet wird.
4. **Fail-loud statt stiller Partialübernahme.** `PositiveInt` und `Percent` lehnen `0`, `"100%"`, Brüche, Strings und `null` mit Feldpfad ab; `decodeEncoded` verwirft bei `compaction.thresholds` die gesamte Liste statt gültige Einträge zu behalten. Ein Tippfehler kann nicht halb wirksam werden.
5. **Ordnungsfreiheit als Vertrag.** Die Klassenliste wird vor der Auswahl sortiert; die Reihenfolge im `opencode.json` ist irrelevant. Die kleinste Klasse, die das Fenster abdeckt, gewinnt – deterministisch, auch wenn der User die Liste anders anlegt.
6. **Migration ist ein Value.** `thresholds: []` stellt das alte Verhalten exakt wieder her; alle neuen Felder sind optional. Bestehende Konfigurationen bleiben gültig.
7. **WHY-in-Code an jeder Entscheidung.** Priorität, `min`, unbekanntes Fenster, Sortierung und Rundung sind im Quellcode mit `WHY (pQp)`-Kommentaren fixiert und durch deterministische Tests (`C01–C06`, Schema-Tests, Normalisierung) gegen Rückbau abgesichert.

## 4 · Was empirisch passiert ist

Ein lokaler Fork-Lauf mit `ollama/ibm/granite4.1:3b` bei 64k Testfenster und demselben ~123-KB-Prompt:

| Schwelle | Compactions | Folgeprompt |
|---|---:|---|
| 60 % (38,4k) | **1** (`completed`, `reason: auto`) | 191 input + 14.005 cache read |
| 90 % (57,6k) | **0** (Kontrolle) | 16.382 input |

Damit sind Auslösung *und* Schwellenabhängigkeit belegt, nicht nur ein einzelner Erfolgsfall.

Der WARN-Befund ist ebenso aufschlussreich: Bei 25,6k Schwelle und 15k `keep` lief die Compaction 154-mal hintereinander, weil Systemprompt + `keep` die Schwelle bereits überschritten. Das ist keine Schleife im Code, sondern eine untere physikalische Grenze jeder Schwellenkonfiguration. Genau deshalb steht die Regel „Schwelle deutlich über Systemprompt + `keep`" in `INSTRUCTIONS.md` statt als heuristischer Debug-Hinweis irgendwo in einem Log.

## 5 · Bewusste Grenzen und Alternativen

- **Default-Klassen ändern das Verhalten ohne Opt-in.** Das ist Absicht und zugleich der Punkt, den ein Upstream-Reviewer zuerst prüfen wird. `thresholds: []` ist der saubere Rückweg.
- **`context-usage` zeigt weiterhin `B`.** Die Anzeige ist die Request-Grenze, nicht die Auslöseschwelle; beides zu vermischen würde den Nutzer über die tatsächliche Kapazität täuschen.
- **Native Compaction und `keep` sind unberührt.** Dieses Paper beantwortet *wann*, nicht *was* zusammengefasst wird. Das zweite Paper (Skill-Adherence) beantwortet *was danach erhalten bleibt*.
- **Statt Plugin:** Ein Plugin kann die Auslöseschwelle nicht in die bestehende `due()`-Entscheidung und die Hintergrundvorbereitung einschleifen, ohne dieselben Core-Dateien zu patchen; ein eigener Reconciler wäre ein zweiter, konkurrierender Zeitpunkt. Der Core-Eingriff ist hier der kleinere Eingriff.

## 6 · Kernaussage

Die Schönheit der Lösung liegt nicht in einer neuen Zahl, sondern in der **Trennung von Schutz und Ziel**: Der bestehende Deckel bleibt unantastbar, die neue Schwelle darf ihn nur nach unten ergänzen, und die Prioritätskette macht widersprüchliche Wünsche eindeutig. Kontextklassen ersetzen Modell-Listen, sodass die Regel mit dem Modellmarkt wächst statt hinter ihm herzulaufen.
