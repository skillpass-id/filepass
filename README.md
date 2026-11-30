# FilePass

Titkosított, peer-to-peer fájlszinkronizáló **interneten keresztül**, egyetlen `.env` szinkronizációs kulccsal, Rustban írva.

## Főbb jellemzők

- **Működik az interneten keresztül (NAT mögül is):** A [iroh](https://www.iroh.computer/) QUIC P2P hálózati rétegre épül (automatikus NAT hole-punching, titkosított végpontok és relay fallback, nyilvános kulcsú azonosítás).
- **Végponttól végpontig titkosított és kulccsal zárt:** A `.env` fájlban lévő `FILEPASS_KEY` nélkül egyetlen idegen gép sem tud csatlakozni (kölcsönös MAC + QUIC TLS hitelesítés).
- **Több gép szinkronizálása:** Az első gép generál egy kulcsot (`FP-XXXX-XXXX-XXXX-XXXX-XXXX`), a többi gépen pedig elég ugyanezt a kulcsot megadni — minden gép `~/FilePass` mappája folyamatosan azonos marad.
- **Teljes tükör-szinkron biztonságos kukával:** A létrehozás, módosítás és törlés is szinkronizálódik, de a más gépről érkező törlések végleges törlés helyett a `~/FilePass/.filepass-trash/` mappába kerülnek.
- **Minimális erőforrás-igény:** Eseményvezérelt fájlfigyelő + cache-elt SHA-256 állapot (`state.json`) + 256 KiB-os streamelt átvitel.
- **macOS felső menüsáv ikon + automatikus indulás:** A SkillPass.ID logójával fut a felső menüsávban Dock ikon nélkül (`LaunchAgent`), Linuxon pedig `systemd --user` szolgáltatásként.
- **Előfordított bináris telepítő:** Nem kell Rust fordító a cél gépeken.

## Gyors telepítés (minden gépen)

```sh
curl -fsSL https://raw.githubusercontent.com/skillpass-id/filepass/main/install.sh | sh
```

A telepítő letölti az aktuális előfordított binárist a GitHub Releases-ből, megkérdezi, hogy:
1. **Új kulcs generálása (első gép)** – legenerál egy `FP-...` kulcsot,
2. **Meglévő kulcs megadása (további gépek)** – bekéri az első gép kulcsát,

majd beállítja a háttérben történő automatikus indulást és elindítja a programot.

## Használat és parancsok

```sh
filepass                    # Indítás (macOS menüsáv ikon + háttér szinkron; Linux daemon)
filepass daemon             # Headless háttérszolgáltatás indítása
filepass init               # Interaktív kulcsbeállító varázsló
filepass init --key FP-...  # Csatlakozás meglévő kulccsal parancssorból
filepass key                # Aktuális kulcs kiírása
filepass status             # Végpont ID, mappa és ismert társgépek listázása
filepass install-autostart  # Automatikus indulás engedélyezése
filepass uninstall-autostart
```

## Konfiguráció (`.env`)

Alapértelmezett helye: `~/.config/filepass/.env` (minta: [`.env.example`](.env.example)):

```dotenv
FILEPASS_KEY=FP-XXXX-XXXX-XXXX-XXXX-XXXX
FILEPASS_ROLE=host
FILEPASS_SYNC_DIR=~/FilePass
FILEPASS_DEVICE_NAME=my-mac
FILEPASS_SYNC_INTERVAL_SECS=15
FILEPASS_AUTH_MODE=psk

# Jövőbeli SkillPass.ID OAuth bejelentkezéshez előkészítve:
# SKILLPASS_ISSUER=https://skillpass.id
# SKILLPASS_CLIENT_ID=
```

## Jövőbeli fejlesztés: SkillPass.ID Auth

Az `auth` modul és a `.env` struktúra már előkészíti a későbbi `https://skillpass.id` OAuth/OIDC integrációt, amellyel a gépek manuális kulcsmásolás nélkül, SkillPass.ID fiókon keresztül is összekapcsolhatók lesznek.
