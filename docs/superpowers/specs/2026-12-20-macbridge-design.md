# macbridge — Design

Status: umgesetzt, siehe Abweichungen am Ende. Datum: 2026-12-20.

## Zweck (warum)

Ein altes MacBook ist per Tailscale erreichbar und soll Build- und Test-Server werden: iOS-Builds, iOS-Simulator starten, und ein Agent testet darin die App. Heute läuft TigerVNC, aber der Mac-Bildschirm erscheint auf Windows ca. 3x zu groß, und es gibt keinen Weg, dass ein Agent den Mac bedient. macbridge ist **ein** Windows-Programm in Rust, das (1) den Mac-Bildschirm sauber anzeigt, (2) denselben Bildschirm plus ein SSH-Terminal als MCP-Server für Agenten anbietet und (3) lange Agent-Läufe direkt auf dem Mac startet.

## Ziele

1. VNC-Viewer, der auf Windows korrekt skaliert (DPI-bewusst, "Fit to window", 1:1, Zoom) und gut aussieht.
2. Zugangsdaten (Host, Benutzername, Passwort) werden einmal eingegeben; danach verbindet sich alles automatisch (auch Wiederverbindung).
3. MCP-Server mit zwei Werkzeug-Gruppen:
   - **screen**: `screenshot`, `click`, `double_click`, `drag`, `type`, `key`, `scroll`, `screen_size`.
   - **terminal**: `ssh_exec` (Befehl, Ausgabe, Exit-Code) und eine persistente Shell-Sitzung, ohne Bilder.
4. **Modus 1 (kurzer Test):** Claude Code auf Windows nutzt den MCP der laufenden App; der Nutzer sieht live im Fenster zu.
5. **Modus 2 (langer Lauf):** Ein Knopf in der App startet per SSH `claude` in `tmux` auf dem Mac. Der Lauf überlebt Verbindungsabbrüche; die App zeigt Status und Log und kann wieder andocken.

## Nicht-Ziele

- Kein Fork von TigerVNC; TigerVNC ist nur Referenz und Testgegenstück.
- Kein Dateiübertragungs-Manager, keine Audio-Weiterleitung, kein Multi-Monitor-Management, kein Mehrbenutzerbetrieb.
- Kein Server-Programm auf dem Mac für die Bildschirmaufnahme (Variante C, später möglich).
- Keine Unterstützung für öffentliche Netze: nur Zugriff über Tailscale.

## Anti-Ziele (wäre ein Fehlschlag, auch wenn es technisch läuft)

- Viewer ist wieder zu groß/unscharf auf dem Windows-Display.
- Der Nutzer muss nach der Ersteinrichtung noch Zugangsdaten eintippen.
- Der Agent bekommt ungefragt Zugriff aus dem Netzwerk (MCP lauscht nur auf localhost).
- Passwörter liegen im Klartext in Dateien oder Logs.

## Ansätze (Auswahl: A, vom Nutzer gewählt)

- **A. Eine Rust-App für alles (gewählt):** GUI, VNC-Client, MCP-Server und SSH in einem Prozess. Eine Verbindung, der Nutzer sieht dem Agent live zu, Zugangsdaten an einer Stelle. Nachteil: mehr Code in einem Stück.
- **B. Zwei Programme (Viewer + MCP):** einfacher, aber zwei VNC-Verbindungen, kein Live-Zusehen, doppelte Zugangsdaten. Verworfen.
- **C. Mac-seitiger Server (`screencapture`, `simctl`):** schneller und sparsamer, aber kein VNC und braucht macOS-Berechtigungen. Als spätere Ergänzung für Modus 2 vorgemerkt, nicht als Basis.

## Entscheidungen (Annahmen des Entwicklers, vom Nutzer nicht einzeln bestätigt)

- Sprache Rust, ein Cargo-Projekt, Windows 11 als Hauptziel.
- GUI: `egui`/`eframe` (ein Binary, kein Webview). Das Bild wird als Textur gezeichnet; Skalierung über `pixels_per_point`, Eingaben werden auf Mac-Koordinaten zurückgerechnet.
- VNC/RFB: bestehendes Crate bevorzugen (z. B. `vnc-rs`); falls der Mac-Server einen nicht unterstützten Auth-Typ nutzt (siehe Offene Punkte), Auth selbst ergänzen.
- SSH: `russh` (reines Rust, keine OpenSSH-Abhängigkeit). Login per Schlüssel bevorzugt, Passwort als Rückfall.
- Zugangsdaten: Crate `keyring` (Windows-Anmeldeinformationsspeicher). Nichts davon in Konfig-Dateien oder Logs.
- MCP: eigener Server in der App über Streamable HTTP, **nur** `127.0.0.1`, mit zufälligem Token, das die App beim Start in eine Konfigzeile für `claude mcp add` schreibt. Zusätzlich `macbridge --stdio` als dünner Weiterleiter zur laufenden App, falls ein Client nur stdio kann.
- Modus 2: SSH auf den Mac, `tmux new -d -s macbridge-agent 'claude …'`; Status per `tmux has-session`, Log per `tmux capture-pane`. Der Prompt für den Lauf wird in der App eingegeben.
- Bildformat für `screenshot`: PNG, optional auf max. Breite herunterskaliert (Standard 1280), damit Agenten nicht riesige Bilder bekommen.

## Reihenfolge der Umsetzung

1. Verbindungs-Spike: VNC-Handshake gegen den Mac, herausfinden welcher Server/Auth läuft (Risiko zuerst).
2. Viewer: Bild, DPI-Skalierung, Maus/Tastatur, Wiederverbindung, Zugangsdaten einmalig.
3. MCP screen-Tools.
4. SSH + MCP terminal-Tools.
5. Modus 2 (tmux-Start, Status, Log).
6. Design-Feinschliff.

## Offene Punkte (für den Builder)

- **Welcher VNC-Server läuft auf dem Mac?** macOS Screen Sharing nutzt Apple-Auth (Benutzername + Passwort, Typ 30); das muss das gewählte Crate können, sonst selbst implementieren. Wird in Schritt 1 geklärt.
- Mac-Modell und macOS-Version (alter Intel-Mac?): bestimmt, welche Xcode-/Simulator-Versionen möglich sind, nicht den Viewer.
- Ist Rust (`rustup`, MSVC-Build-Tools) auf dem Windows-Rechner installiert? Sonst zuerst einrichten.
- Auf dem Mac nötig für Modus 2: `claude` installiert und angemeldet, `tmux` vorhanden, SSH ("Entfernte Anmeldung") aktiv.
- Tastenkombinationen Windows→Mac (Strg ↔ Cmd) als Einstellung, Standard: Strg wird zu Cmd.

## Tests

- Je Werkzeug ein Smoke-Test gegen den echten Mac (Screenshot hat erwartete Größe, `ssh_exec echo ok` liefert Exit-Code 0).
- Ein Unit-Test für die Koordinatenumrechnung Fenster→Mac (hier ist der 3x-Fehler zu Hause).

## Abweichungen bei der Umsetzung

- **Eigener RFB-Client** statt Crate: macOS Screen Sharing nutzt Apple-Auth (Typ 30, Benutzername + Passwort); gegen den echten Mac verifiziert. Encodings: Raw, CopyRect, ZRLE, DesktopSize.
- **`screen` statt `tmux`** für Modus 2: auf dem Mac ist `screen` vorinstalliert, `tmux` nicht.
- **MCP nur über HTTP** (kein `--stdio`-Weiterleiter): Claude Code spricht HTTP direkt.
- **Keine persistente Shell-Sitzung**: `ssh_exec` hat dafür `cwd`; für Langläufer gibt es Modus 2.
- **russh mit `ring`-Backend** statt aws-lc (spart NASM-Abhängigkeit auf Windows).
- Mac im Test: Intel MacBook Pro, macOS 15.8, Display 2560x1600, Xcode vorhanden aber `xcrun simctl` nicht gefunden (Developer-Verzeichnis prüfen).
- Manuell gegen den echten Mac verifiziert: Eingabe im GUI-Fenster (Strg+Leertaste öffnet Spotlight, Tippen, Escape), MCP-Tools, und der Agent-Ablauf (start/status/log/stop) mit einem Platzhalter-`claude`. Mausklicks im GUI-Fenster sind ebenfalls verifiziert (Klick auf das Spotlight-Symbol der Menüleiste). Nicht verifiziert: ein Lauf mit echtem `claude` (auf dem Mac nicht installiert und nicht angemeldet).
