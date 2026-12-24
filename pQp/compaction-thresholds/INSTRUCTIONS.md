# Agentenanleitung: automatische Compaction-Schwellen einrichten

Gilt für den aktuellen Branch `thresholds-contribution`. Vor dem Vorschlag die verwendete Konfiguration sowie `packages/schema/src/config/compaction.ts`, `packages/schema/src/provider.ts` und `packages/core/src/session/compaction.ts` auf diesem Branch prüfen. Nichts aus einem älteren verlinkten Commit übernehmen.

## Dem Nutzer erklären

Die neue Schwelle steuert, **wann** automatisch zusammengefasst wird. Der vorhandene Buffer begrenzt weiterhin den Request. Der wirksame Auslöser ist `E = min(B, T)`: `B` ist die bestehende Buffer-Grenze, `T` die neue Zielschwelle. Die neue Einstellung kann Compaction nur vorziehen. Sie bestimmt nicht, welche Skills erhalten bleiben, und ändert weder provider-native Compaction noch die angezeigte Request-Grenze von `context-usage`.

| Einstellung | Werte und Wirkung |
| --- | --- |
| `compaction.thresholds` | Globale Klassen `[{ "context": positive Ganzzahl, "percent": "1%" bis "99%" }]`; die kleinste passende Klasse gewinnt, oberhalb der letzten gilt die letzte |
| `compaction.thresholds: []` | Klassen ausschalten und beim bisherigen Buffer-Verhalten bleiben |
| `providers.<id>.settings.compactionThreshold` | Positive Ganzzahl in Input-Tokens für einen Provider |
| `providers.<id>.settings.compactionThresholdPercent` | Anteil am bekannten Kontextfenster als Prozentstring |
| `providers.<id>.models.<id>.settings.*` | Entsprechende modellbezogene Werte überschreiben Providerwerte |
| `compaction.buffer` | Bestehende Reserve als nichtnegative Tokenzahl oder gültiger Prozentstring |
| `compaction.keep.tokens` | Nichtnegative Tokenzahl des erhaltenen jüngeren Verlaufs |
| `compaction.auto`, `compaction.background` | Bestehende Schalter für automatische beziehungsweise vorbereitete Zusammenfassung |

Ohne eigene Klassen gelten 300000 → 80 %, 600000 → 50 %, 1300000 → 30 %, 5000000 und größere Fenster → 12 %. Eine eigene Liste ersetzt diese Vorgaben vollständig. Ein absolutes Modell/Provider-Limit gewinnt vor einem entsprechenden Prozentwert, dieser vor Klassen. Die tatsächliche Provider- und Modell-Ebene aus der effektiven Konfiguration prüfen; keine veralteten Singular-Pfade blind kopieren. Ist das Fenster unbekannt, bleibt das bisherige Buffer-Verhalten. Ungültige Klassen verwerfen die Liste bei der Normalisierung. Ein Ziel unter Systemprompt plus `keep` kann wiederholte Compaction auslösen; die Größen vor einer Empfehlung abschätzen.

## Gespräch und Umsetzung

1. Frage nach Ziel (Kosten, Qualität, frühes Zusammenfassen), verwendeten Modellen und Kontextfenstern, gewünschtem Geltungsbereich, aktueller Konfigurationsdatei, `keep`, `buffer` und bestehender Provider-/Modell-Überlagerung. Stelle Defaults und sämtliche obigen Wahlmöglichkeiten dar. Wenn nur „optimal“ gefragt wird, erkläre zuerst die aktiven Defaults; erfinde keine Modellwerte.
2. Lese die tatsächliche Konfiguration. Erkläre für jedes betroffene Modell den gewählten Kandidaten `T`, die wirksame Grenze `B`, `E` und die Priorität. Bei unbekanntem Kontextfenster oder fehlenden Werten kennzeichne die Berechnung als offen. Kläre widersprüchliche Einstellungen im Gespräch.
3. Zeige die ausgewählten Dateipfade, die exakten vorgesehenen Werte und den Rückbau. Biete vor der Änderung optional einen Git-Commit/Branch oder, wenn Git fehlt oder ungeeignet ist, eine Dateikopie beziehungsweise den gewünschten Backupweg an. Erstelle keine Sicherung ohne Auswahl und Freigabe.
4. Warte auf ein ausdrückliches Go zum konkret gespiegelten Zustand einschließlich etwaiger Sicherung. Ohne Go keine Dateien ändern. Nach einer Korrektur erneut spiegeln und ein neues Go einholen.
5. Ändere ausschließlich vereinbarte Felder, bewahre sonstige Konfiguration und prüfe danach Schema/Normalisierung und den effektiven Auslöser. Teste nicht an einer laufenden produktiven Sitzung ohne separate Zustimmung.

## Rückbau

Vor dem Schreiben den Ausgangszustand merken. Entferne nur neu gesetzte Overrides und setze eigene Klassen auf `[]`, wenn das bisherige Buffer-Verhalten gewünscht ist; bestand vorher eine Klassenliste, stelle genau diese wieder her. Eigene Änderungen an `buffer`, `keep`, `auto` oder `background` nur auf die vorherigen Werte zurücksetzen. Zeige den Rückbau vorab und hole erneut ein ausdrückliches Go ein.
