# FilePass Változásnapló (Changelog)

## v0.3.0
- Automatikus GitHub Releases frissítésfigyelő (induláskor + 4 óránként + kézi ellenőrzés).
- Egykattintásos alkalmazás-frissítés és visszaállás (rollback) SHA-256 ellenőrzéssel a webes felületről, a tálca menüből vagy a `filepass update` / `filepass versions` parancsokkal.
- Új **Névjegy és verziókezelés** nézet a felületen: megjeleníti az aktuális verziót, a fejlesztőt (*SuperSkiller.com ZRt. · Kerek István*), valamint az összes elérhető kiadás leírását és visszaállítási gombját.
- Dinamikus tálca menüpont, amely azonnal jelzi, ha újabb verzió érhető el (`⬆️ Új verzió elérhető`).

## v0.2.0
- Tiszta monokróm / fehér tálca ikonok: macOS Template mód + Windows sötét/világos tálca témadetektálás + beágyazott többméretű `.ico`.
- Helyi hálózati (LAN) közvetlen felfedezés (`iroh-mdns-address-lookup`) és útvonal-kijelzés (`⚡ LAN` / `🌐 Internet P2P` / `🔁 Relay`).
- Teljes Windows támogatás (`install.ps1` PowerShell telepítő, Windows Startup, Git Bash detektálás az `install.sh`-ban).
- Beépített helyi állapotfelület (`Állapot és gépek megnyitása`): társgépek, fájlonkénti szinkronizáltság és 1 kattintásos kuka-visszaállítás.
- Mappa kitűzése a Finder / Intéző / Linux könyvjelzők közé (`filepass pin-folder`), ütközésvédelem és `.filepassignore`.

## v0.1.0
- Első nyilvános kiadás: internetes QUIC P2P titkosított fájlszinkronizálás egyetlen `.env` kulccsal (`FP-...`).
- Biztonságos tükör-törlés (`.filepass-trash/`), macOS felső menüsáv ikon, háttérben futó automatikus indítás (`LaunchAgent` / `systemd --user`) és előfordított `install.sh` telepítő.
