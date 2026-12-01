# FilePass

Titkosított, peer-to-peer fájlszinkronizáló **helyi hálózaton (LAN mDNS) és interneten keresztül**, egyetlen `.env` szinkronizációs kulccsal, Rustban írva.

## Főbb jellemzők (`v0.5.2`)

- **Profi SkillPass.ID webes felület:** Letisztult világos/sötét/rendszer téma (`https://skillpass.id/` arculat), KPI összegző kártyák, navigációs fülek, maszkolt kulcskezelés, fájlszűrők, alkalmazáson belüli modális párbeszédablakok és toast-értesítések.

- **Dropbox-stílusú folytatható nagyfájl-átvitel (2 GB+):** Tartalom-azonosított `.filepass-partial/` részadat-kezelés (`RequestFileFrom` bájt-offsettel), 256 KiB-os streamelt QUIC blokkok és élő sebességkijelzés — megszakadás esetén onnan folytatja, ahol abbahagyta.
- **Óraeltérés-biztos, azonnali mappaátnevezés és üres mappák szinkronja:** Monoton HLC logikai óra (`logical_clock_ms`) védi az átnevezéseket több gép közötti óraeltérés esetén is; a nagy fájlokat 0 bájt hálózati forgalommal helyben mozgatja át, és a webes felületről (`✏️ Átnevezés`) is átnevezhetők a mappák.
- **Mappaszerkezet, jogosultságok és 1-az-1 partnermappa:** Minden almappa beállítható 🌐 *Közös*, 🔒 *Csak ezen a gépen*, 🤝 *1-az-1 csere mappa (csak két adott gép között)* vagy 👥 *Kiválasztott gépek* módra — a jogosultságok létrehozása és későbbi módosítása is automatikusan szinkronizálódik a partnerekhez.
- **Automatikus frissítésfigyelő, 1 kattintásos frissítés és visszaállás (rollback):** A program automatikusan ellenőrzi a GitHub Releases kiadásokat, a menüsávban és a webes felületen is jelzi az új verziót, SHA-256 ellenőrzéssel telepít vagy áll vissza bármely korábbi verzióra (`filepass update` / `filepass versions`).
- **Névjegy és változásnapló:** A helyi UI *Névjegy és verziókezelés* szekciójában minden kiadás változásai és fejlesztői adatai (*SuperSkiller.com ZRt. · Kerek István*) áttekinthetők.

- **Helyi hálózat (LAN) + Internetes P2P:** Ha két gép ugyanazon a Wi-Fi-n / routeren van, mDNS segítségével internet nélkül is megtalálják egymást és közvetlenül a helyi hálózaton küldik az adatot; távolról pedig QUIC hole-punching + titkosított relay biztosítja az elérést.
- **Monokróm felső/alsó tálca ikon + színes mappa-ikon:**
  - macOS-en natív Template ikon (automatikusan fehér sötét menüsávon, fekete világoson) Dock ikon nélkül.
  - Windowson a tálca témájához alkalmazkodó fehér/fekete monokróm ikon + beágyazott `.ico` (`SuperSkiller.com ZRt.`).
- **Beépített állapot- és társgép-felület (`Állapot és gépek megnyitása`):**
  - Csatlakoztatott / ismert gépek listája és útvonaltípusa (`⚡ LAN`, `🌐 Internet P2P`, `🔁 Relay`).
  - Fájlonkénti szinkron-állapot (`✅ Mindenhol szinkronizálva`, `🔄 Részben`).
  - Biztonságos kuka (`.filepass-trash`) tartalma és 1 kattintásos visszaállítás.
- **Ütközésvédelem és `.filepassignore`:** Párhuzamos offline szerkesztésnél `(ütközés - GépNeve ...)` másolatot készít adatvesztés nélkül, és automatikusan kizárja az átmeneti fájlokat (`~$*`, `.DS_Store`, stb.).
- **Mappa kitűzése a fájlkezelőbe:** macOS Finder mappa-ikon + oldalsáv, Windows Gyors elérés (`Quick Access`), Linux GTK könyvjelzők.

## Gyors telepítés (fordítás nélkül)

### macOS és Linux (vagy Windows Git Bash)
```sh
curl -fsSL https://raw.githubusercontent.com/skillpass-id/filepass/main/install.sh | sh
```

### Windows (PowerShell)
```powershell
irm https://raw.githubusercontent.com/skillpass-id/filepass/main/install.ps1 | iex
```

1. Az **első gépen** válaszd az `1) Új kulcs generálása` opciót (`FP-XXXX-...`).
2. A **többi gépen** válaszd a `2) Meglévő kulcs megadása` opciót és írd be ugyanazt a kulcsot.
3. Minden gép `~/FilePass` mappája folyamatosan szinkronizálva marad a háttérben, és minden bejelentkezéskor automatikusan elindul.

## Parancssori használat

```sh
filepass                    # Indítás (macOS / Windows tálca ikon + UI + háttér szinkron)
filepass daemon             # Headless háttérszolgáltatás
filepass init               # Interaktív kulcsbeállító varázsló
filepass init --key FP-...  # Csatlakozás meglévő kulccsal
filepass key                # Aktuális kulcs kiírása
filepass status             # Végpont ID, társgépek és helyi UI link
filepass ui                 # Állapotfelület megnyitása böngészőben
filepass versions           # Elérhető GitHub kiadások és változásnapló listázása
filepass update             # Frissítés a legújabb verzióra (vagy: --version v0.2.0)
filepass pin-folder         # Mappa kitűzése a Kedvencek / Gyors elérés közé
filepass install-autostart  # Automatikus indulás engedélyezése
filepass uninstall-autostart
```
