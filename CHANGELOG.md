# FilePass Változásnapló (Changelog)

## v0.4.1
- **Állandó lokális UI port (`127.0.0.1:47831`) és megőrzött token:** A nyitott böngészőfül újraindítás és frissítés után is automatikusan újracsatlakozik (`🔄 Automatikus újracsatlakozás…`), nincs több `ERR_CONNECTION_REFUSED` véletlenszerű portváltás miatt.
- **Favicon hitelesítés javítása:** A `/favicon.ico` és `/favicon.svg` token nélkül is `200 OK`-val töltődik be (nincs `401 Unauthorized` a böngészőben).
- **Okosabb `filepass update`:** A `latest` ellenőrzés nem írja felül a már újabb helyi verziót régebbivel, sikeres telepítés után pedig automatikusan újraindítja a háttérszolgáltatást (`LaunchAgent` / `systemd` / Windows).

## v0.4.0
- **Nagy fájlok (2 GB+) gyors és stabil átvitele:** Megszüntetve a 20 másodperces teljes munkamenet-időtúllépés (helyette 1 MiB-os streamelt blokkok és 45 másodperces csomagközi tétlenségi timeout), valamint nem-blokkoló háttér-hashelés és párhuzamos munkamenet-ütközés elleni védelem.
- **Pontos Online / Offline és élő átviteli csík:** A társgép azonnal Online státuszba vált a kézfogás után, a felület tetején pedig élő előrehaladási csík (`%`, MB/GB, MB/s) mutatja a nagy fájlok küldését/letöltését.
- **Mappaszerkezet és mappaszintű jogosultságok:** A felületről minden almappa külön beállítható: 🌐 *Közös (minden gép)*, 🔒 *Csak ezen a gépen (Privát)* vagy 👥 *Kiválasztott gépek* (opcionális *Csak olvasás* joggal), kétirányú szerver- és kliensoldali kényszerítéssel.
- **macOS `Icon\r` kizárás és Finder-segítség:** A macOS mappa-ikon fájl (`Icon\r`) kizárva a szinkronból, valamint új **Mutatás Finderben (⌃⌘T)** gomb a könnyű Kedvencekhez tűzéshez.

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
