# FilePass Változásnapló (Changelog)

## v0.5.6
- **Windows alvás/ébredés utáni UI-kapcsolat javítása ([ui.rs](src/ui.rs), [engine.rs](src/engine.rs)):** A helyi webes UI szerver `accept()` hurok már nem áll le egyszeri hálózati/ébredési hibától, az olvasási lépések és a frissítés-ellenőrzés (`http_api_client`, `AbortController`) pontos időtúllépést kaptak, a falióra-alapú alvás-észlelés pedig felébredéskor automatikusan újracsatlakoztatja az `iroh` P2P végpontot és lefuttatja a frissítés-ellenőrzést.
- **PowerShell CLI kimenet javítása ([main.rs](src/main.rs), [install.ps1](install.ps1)):** Eltávolítva a `windows_subsystem = "windows"` attribútum, így `filepass --version`, `filepass update`, `filepass key` és társai rendesen kiírnak és megvárják a terminálban (a háttérbeli újraindítás pedig `CREATE_NO_WINDOW`-val ablakvillanás nélkül fut). Javítva az `install.ps1` `filepass ui` feliratának PowerShell backtick-elérése is.
- **Egymagosított macOS CI kiadási munkafolyamat:** Mindkét Apple architektúra (`aarch64` és `x86_64`) egyetlen `macos-latest` futón készül, így a GitHub kiadások sorbanállás nélkül publikálódnak.

## v0.5.5
- **Nem blokkoló, élő fázisjelzős frissítés (`#updateProgressBanner`):** A webes felületen a *„Frissítés indítása”* / *„Visszaállás”* gomb azonnal elindul, bezárja a megerősítő ablakot, letiltja a dupla kattintást, és élő folyamatjelző sávval mutatja minden lépést (*Kiadás lekérése → Letöltés MB / % → SHA-256 ellenőrzés → Kicsomagolás és csere → Újraindulás*).
- **Egyértelmű frissítés-ellenőrzés visszajelzés:** A *„Frissítések keresése”* gomb pontos toast és szöveges visszajelzést ad (*„Nincs újabb verzió (naprakész)”* vagy *„Új verzió elérhető”*).

## v0.5.4
- **Windows frissítés (`filepass update`) és újratelepítés javítása:** Megszüntetve az a hiba, hogy a Windowsos frissítő újraindításkor `taskkill`-lel önmagát is leállította (most csak a többi `filepass.exe` folyamatot állítja le `PID ne` szűrővel), a futó bináris cseréje egyedi `.old.<timestamp>` tartalékkal működik, és az `install.ps1` telepítés/újratelepítés előtt tisztán leállítja a háttérfolyamatot.
- **Teljes eltávolítás (`filepass uninstall`, `uninstall.ps1`, `uninstall.sh`):** Egyparancsos program-eltávolítás a szinkronizált fájlok (`~/FilePass`) biztonságos megőrzésével (opcionális `--purge` / `-Purge` kapcsolóval a konfigurációhoz is).
- **Hibabejelentés és diagnosztika (`support@skillpass.id`):** Új **„Hibabejelentés”** gomb a felületen kitakart (kulcs- és tokenmentes) diagnosztikával, 1 kattintásos e-mail küldéssel (`support@skillpass.id`) és GitHub/SkillPass.ID hibajegy-nyitással, valamint egyértelműsített helyi daemon hibaüzenettel.

## v0.5.3
- **Szinkron kulcs beállítása / cseréje a webes felületről:** A felső sávban új **„Kulcs beállítása”** gomb és párbeszédablak (`POST /api/key/set`) érhető el, amellyel telepítés után bármikor beilleszthető egy másik gép `FP-...` kulcsa vagy generálható új kulcs — mentéskor automatikusan törlődnek a régi társ-gyorsítótárak és újraindul a háttérfolyamat.
- **Kérdésmentes (Zero-Prompt) telepítés:** Sem Windows (`install.ps1`), sem macOS/Linux (`install.sh`) nem kér kulcsot a terminálban; a telepítés azonnal lefut és elindítja a programot, a másik géphez való csatlakozás pedig kényelmesen a webes UI-ból vagy a tálca menüből történik.
- **Operációs rendszerhez igazított fájlmegnyitás gomb:** Windows-on *„Mutatás Intézőben”*, macOS-en *„Mutatás Finderben (⌃⌘T)”*, Linuxon *„Mutatás Fájlkezelőben”* felirat jelenik meg.

## v0.5.2
- **Profi SkillPass.ID dizájn és felület (`https://skillpass.id/`):** Teljesen megújult, letisztult webes állapotfelület a SkillPass.ID színsémájával, szivárvány-spektrum fejléccsíkkal és hiteles SkillPass.ID lábléccel (*SuperSkiller.com ZRt.*).
- **Világos / Sötét / Rendszer téma + navigációs fülek:** Alapértelmezett tiszta világos mód és 3-állású témaváltó (`Világos` / `Sötét` / `Rendszer`), ragadós navigációs sáv (*Áttekintés*, *Mappák*, *Fájlok*, *Kuka*, *Névjegy*) és 4 áttekintő KPI kártya.
- **Korszerű UX részletek:** Maszkolt szinkron kulcs megjelenítő/rejtő gombbal, fájlszűrő kapszulák (*Összes*, *Szinkronizált*, *Folyamatban*, *Csak helyi*), valamint modern alkalmazáson belüli párbeszédablakok és toast-értesítések böngésző felugrók helyett.

## v0.5.1
- **Óraeltérés-biztos logikai óra (Hybrid Logical Clock / HLC):** Ha több gép között több másodperces vagy perces rendszeróra-eltérés van, az átnevezett mappák, áthelyezett fájlok és törlések akkor is mindig szigorúan frissebb időbélyeget kapnak (`logical_clock_ms`), így a többi gép sosem írja felül vagy kukázza vissza tévesen a friss módosításokat.
- **Módosított mappajogosultságok élő szinkronizálása (`FolderScopeUpdate`):** Ha egy korábban korlátozott (`1-az-1` vagy *Kiválasztott gépek*) mappát átállítasz *Közös (minden gép)* vagy más partner-listára, az új beállítás automatikusan továbbterjed a többi gépre (és a mappa tartalmának időbélyegét is frissíti, hogy azonnal megjelenjen).
- **Mappa átnevezése közvetlenül a webes felületről (`✏️ Átnevezés`):** A mappakártyákról is biztonságosan átnevezhető bármelyik almappa (a jogosultsági szabályt is automatikusan átköltöztetve), az azonnali helyi mozgatás pedig `(méret + módosítási idő)` egyezéskor kihagyja a felesleges több gigabájtos újra-hashelést.

## v0.5.0
- **Dropbox-stílusú folytatható streamelt nagyfájl-átvitel (2 GB+):** A megszakadt nagy fájlok részletei megmaradnak a `.filepass-partial/<sha256>.part` tárolóban, így újracsatlakozáskor pontosan onnan folytatódik a letöltés (`RequestFileFrom` + átviteli csík folytatási jelzéssel), nem nulláról.
- **Visszafelé kompatibilis 256 KiB-os drót-blokkméret (`WIRE_CHUNK_LEN`):** Kijavítva a `v0.3.0` és `v0.4.x` közötti csomagméret-inkompatibilitás, ami nagy fájloknál `closed by peer: 0` hibát okozott vegyes verziójú gépek között.
- **Azonnali mappaátnevezés, deduplikáció és üres mappák szinkronizálása:** Mappa vagy nagy fájl átnevezésekor a FilePass felismeri a helyben már meglévő (vagy kukában lévő) azonos SHA-256 tartalmat, és **0 bájt hálózati forgalommal** milliszekundumok alatt áthelyezi; az üres mappák és mappa-törlések/átnevezések pedig tisztán szinkronizálódnak (régi üres mappák eltakarításával).
- **1-az-1 privát partnermappa („Csak ketten”) és automatikus jogosultság-tükrözés:** A társgép kártyán és az új mappa sávban egyetlen kattintással létrehozható két gép közötti exkluzív csere-mappa (`🤝 1-az-1 csere mappa`), amely automatikusan tükrözi a korlátozást a partner gépen is, így egy harmadik gép sosem látja; a mappakártyák pontosan mutatják, mely gépek látják az adott mappát.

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
