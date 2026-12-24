# Agentenanleitung: Skill-Wiederherstellung einrichten

Gilt für den aktuellen Branch `skills-contribution`. Lies vor jedem Vorschlag die tatsächlich verwendete Konfiguration, die verfügbaren Skill-IDs und die aktuellen Schemas in `packages/schema/src/config/compaction.ts` und `packages/core/src/session/skill-adherence.ts`. Diese Anleitung ist keine Erlaubnis, Dateien zu ändern.

## Dem Nutzer erklären

Nach einer zusammenfassenden Compaction kann OpenCode bereits geladene Skill-Anweisungen wieder einfügen. `compaction.skills` fehlt standardmäßig: Wiederherstellung ist aus. `mode: "off"` schaltet aus; `"big"` berücksichtigt alle tatsächlich geladenen Skills; `"custom"` nur die angegebenen, bereits geladenen IDs. Der Modus lädt Skills nicht erstmals. Bei provider-nativer Compaction erscheint lediglich ein Hinweis. Main-Agents sind bei aktivem Modus standardmäßig einbezogen; Subagents nur mit explizitem `agents.<id>: true`. `agents.<id>: false` schließt den Agenten aus.

| Einstellung | Werte und Wirkung |
| --- | --- |
| `compaction.skills.mode` | `off`, `big`, `custom`; Pflichtfeld, wenn der Block vorhanden ist |
| `custom.include` | Nichtleere Liste existierender Skill-IDs für `custom`; Reihenfolge bleibt erhalten |
| `warn` | Positive ganzzahlige Prozente `notice < strong < stop <= 100`; Standard 10/25/50 |
| `agents` | Agent-ID auf `true` oder `false`; ohne Eintrag Main an, Subagent aus |
| `big.followup` | Optionales `true`; festes Verhalten: später geladene Skills werden berücksichtigt |

Der Anteil bezieht sich auf den geschätzten Kontext einschließlich wiederherzustellender Skills. Oberhalb von 10 % wird hingewiesen, ab 25 % stärker gewarnt; bei 50 % oder wenn der projizierte Kontext die bestehende Compaction-Grenze erreicht, erfolgt keine Wiederherstellung. Angepasste `warn`-Werte verschieben diese Stufen. Bei einem Stopp wird die Mehrfachauswahl über das `question`-Tool nur bei entsprechender Berechtigung angeboten. Ohne Berechtigung bleibt es beim sichtbaren Stopp. `skill` mit `action: "exclude"` oder `"include"` steuert die spätere Wiederherstellung sitzungslokal; das ändert keine Konfigurationsdatei. Die Wiederherstellung startet das Skill-Setup nicht erneut.

## Gespräch und sichere Einrichtung

1. Erkläre alle obigen Möglichkeiten und Grenzen, einschließlich Tokenkosten und Rückbau. Frage nach gewünschtem Modus, konkreten Skill-IDs, betroffenen Agenten, Warnstufen, verwendeter Konfigurationsdatei und gewünschter Absicherung. Prüfe IDs gegen die aktuelle Registry; erfinde keine Namen. Ein Backup oder Git-Snapshot ist optional anzubieten, falls verfügbar; bei fehlendem Git eine Dateikopie oder den vom Nutzer gewünschten Sicherungsweg anbieten. Keine Sicherung ohne Wahl und Freigabe erstellen.
2. Ermittle die tatsächlich wirksame Konfiguration und den Geltungsbereich der Anweisungen. Suche im betreffenden Nutzerprojekt nach `AGENTS.md`, weiteren geladenen Instruktionsdateien sowie rollenspezifischen Agenten-Overlays. Lies nur erreichbare, zum Projekt gehörende Dateien. Prüfe je konkrete Regel, ob sie Skill-Laden, Skill-Anwendung oder Compaction betrifft. Wiederherstellung ersetzt weder allgemeine Regeln noch Berechtigungen.
3. **Zwingender Stopp 1 – Ergebnisse präsentieren:** Zeige dem Nutzer die Fundstellen und den Wortlaut beziehungsweise eine präzise Zusammenfassung jeder betroffenen Regel, ihre Wirkung und eine begründete Einschätzung: weiterhin erforderlich, überlappend, widersprüchlich oder möglicherweise überholt. Ohne diese Präsentation keine Änderung an Verhaltensdateien.
4. **Zwingender Stopp 2 – besprechen:** Besprich jede mögliche Regeländerung und ihre Folgen mit dem Nutzer. Warte auf seine tatsächliche Rückmeldung; Schweigen oder eine frühere pauschale Bitte ersetzen das Gespräch nicht.
5. **Zwingender Stopp 3 – auswählen:** Der Nutzer wählt für jede betroffene Regel ausdrücklich Beibehalten, Ändern oder Entfernen. Unentschiedene Regeln bleiben unverändert. Ohne Auswahl keine Änderung daran.
6. **Zwingender Stopp 4 – spiegeln:** Zeige die exakten vorgesehenen Dateipfade und Änderungen, die gewählte Konfiguration sowie den Sicherungs- und Rückbauweg. Gib dem Nutzer Gelegenheit zur Korrektur. Jede Korrektur führt zurück zur Besprechung und Auswahl.
7. **Zwingender Stopp 5 – ausdrückliches Go:** Fordere nach dem Spiegeln eine neue, eindeutige Freigabe für genau diese Änderungen. Ein früheres Go, eine allgemeine Arbeitsanweisung oder Zeitablauf genügen nicht. Ohne dieses Go keine Änderung an `AGENTS.md`, Overlays oder anderen Verhaltensdateien. Führe die fünf Stopps auch bei scheinbar kleinen, automatischen oder nur redaktionellen Eingriffen vollständig aus; sie sind nicht überspringbar.
8. Auch Konfigurationsänderungen erst nach Präferenzauswahl, angezeigtem Zielzustand, Backup-Angebot und ausdrücklichem Go ausführen. Schreibe nur ausgewählte Felder; bewahre alle übrigen Werte. Validiere Schema, Skill-IDs und tatsächlich wirksamen Agenten-Scope nach der Änderung. Melde nicht ausgeführte Prüfungen offen.

## Rückbau

Vor dem Schreiben den Ausgangszustand dokumentieren. Für reine Aktivierung `compaction.skills` auf `{"mode":"off"}` setzen oder den neu angelegten Block entfernen, wenn zuvor keiner bestand. Eigene Änderungen an `AGENTS.md` oder Overlays ausschließlich anhand der vorab gezeigten Änderung und der gewählten Sicherung zurücknehmen; nicht pauschal andere Regeln überschreiben. Für den Rückbau gelten erneut die fünf Stopps und ein ausdrückliches Go.
