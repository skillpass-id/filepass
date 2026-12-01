# FilePass — Promptok és tervezési napló

Ez a fájl dokumentálja a projektet létrehozó és továbbfejlesztő kéréseket, valamint a műszaki döntéseket.

## 1. Kiinduló P2P koncepció (`p2p-sync`)
> Kérlek, készíts nekem egy peer-to-peer fájlmegosztót, amit egy .env fájlon keresztül két gép között peer-to-peer tudok megosztani titkosított csatornán keresztül. Tehát az a lényeg, hogy két gépre feltelepítek egy alkalmazást, és ez a két gép csak egymással kommunikál, és a fájlokat áttölti, szinkronizálja ugyanaz a két gép között. A Rustban írd meg ezt a kis mini alkalmazást. Első körben legyen optimalizálva a forrásfájl, a munkafájlok, mindent tedd bele ebbe a mappába, hogy lássam mellette, hogy hogyan dolgozom, hogyan működsz, és a promptokat is mindent mentsünk le hozzá, és a kész programot is csak telepíteni lehessen.

## 2. Internetes P2P, telepítő, macOS menüsáv ikon (`v0.1.0`)
> interneten keresztül kellene, hogy működjön és legyen egy egyszerű telepítő
> legyen a neve: filepass ez menjen fel githubra, letölt egy .sh fájlt ami letölti gitről a fájlokat és ne kelljen compilolni hanem a lefordiított legyen, az első indításnál generál egy kódot, ami a kulcs lesz és a másiknál is meg kell adni.
> egyszerű legyen, az a lényeg, és akár több gépen is lehessen a cél, azt a kódot be tudják állítani és minden gépen, ahova az telepítve van azonos legyen a gépen a mappa és fusson a héttérben, minden gépinduláskor induljon el, minimális gépigénye legyen legyen fent egy pici iconja a mac gépen fent a felső tálcán
> ennek legyen az iconja
> https://skillpass.id/
>
> később tovább fogjuk fejleszteni és skillpass.id authal be lehet lépni és a fiókon kersztül lehet telepíteni, de ez a jövő

## 3. Monokróm tálca ikonok, Windows támogatás, helyi UI, Finder/Intéző kitűzés, LAN mDNS (`v0.2.0`)
> ...fontos, hogy a favicon, ami fönt van az állapotsoron, az fehér legyen, mert ugye a Macen az nem tud másképp megjelenni. Illetve fontos lenne, hogy ez Windowson is működjön... legyen egy olyan felület, ahol azok a kliensek, azok a peer-to-peer oldalak, akik letelepítették ezt a megoldást és ezt a kódot használják, azokat lássuk. És azt is lássuk, hogy a többi helyre le van-e szinkronizálva az adott fájl... a Macen hogy tudnám berakni ezt a helyek közé vagy a kedvencek közé, hogy ez a mappa mindig látszódjon a Finderben is? ... ha például észleli azt, hogy a két gép azonos lokális hálózaton van, akkor ne az interneten keresztül, hanem a hálózaton át küldjék egymásnak az adatot.

## 4. Architektúra döntések (`v0.2.0`)
- **Monokróm tálca ikonok:** `assets/favicon.svg` vektorból generált átlátszó hátterű sziluett (`tray-icon-template.png` macOS Template móddal; `tray-icon-white.png` / `tray-icon-black.png` Windows tálca témadetektálással) + többméretű `assets/filepass.ico`.
- **LAN mDNS + útvonal-besorolás:** `iroh-mdns-address-lookup` (`MdnsAddressLookup`) a helyi hálózati felfedezéshez, `conn.paths()` vizsgálatával (`lan` / `direct` / `relay`).
- **Beépített pehelysúlyú UI (`src/ui.rs`):** `127.0.0.1:0` lokális HTTP szerver véletlen tokennel, valós idejű társgép-listával, fájlonkénti szinkron-mátrixszal és 1 kattintásos kuka-visszaállítással.
- **Ütközésvédelem és `.filepassignore` (`src/state.rs`):** `last_synced_hashes` összevetése alapján automatikus ütközési másolat (`ütközés - GépNeve`) az adatvesztés elkerülésére.
- **Windows + Git Bash támogatás:** Natív `install.ps1` PowerShell telepítő + Windows Git Bash detektálás az `install.sh`-ban + `windows-latest` build a GitHub Actions release workflow-ban.

## 5. Alkalmazás-menedzsment, önfrissítés, visszaállás és névjegy (`v0.3.0`)
> Egy dolgot felejtettem el, hogyan lehet ezt frissíteni, illetve hogyan lehet azt megcsinálni, hogy ha csinálunk frissítést, módosítást, akkor az alkalmazás ezt észrevegye, és egy gombnyomással lehessen a GitHubról letölteni és frissíteni. Ez könnyedén jól működjön és módosítható legyen, és a névjegybe lehessen látni, hogy épp az adott verzióban mi van, mi volt az előzőben, és esetleg vissza lehessen állni egy régebbi verzióra is, hogyha valaki akar. Tehát egy ilyen jó kis alkalmazás menedzsment keretrendszert adjunk hozzá, mert hogyha most éppen telepítem és minden, és akkor tök jó lenne, hogyha ez a funkció működne.

- **Megvalósítás (`src/updater.rs`, `CHANGELOG.md`):**
  - Háttérben futó GitHub Releases API figyelés (induláskor + 4 óránként + kézi gomb), dinamikus tálca menüjelzéssel és UI értesítősávval.
  - SHA-256 `checksums.txt` ellenőrzés letöltés után, a jelenlegi bináris biztonsági mentése (`~/.config/filepass/versions/`), atomikus bináris csere és automatikus újraindítás.
  - Névjegy és verziótörténet UI felület frissítési és visszaállítási gombokkal, valamint `filepass update` / `filepass versions` CLI parancsok.

## 6. Nagy fájlok (2 GB+) javítása, valós idejű átvitel, mappaszerkezet és jogosultságkezelés (`v0.4.0`)
- **Diagnosztizált okok (`~/Library/Logs/filepass.log`):** A 20 másodperces teljes munkamenet-időtúllépés megszakította a 2,3 GB-os videó szinkronizálását, tévesen *Offline* státuszra állította a társgépet és 15 másodpercenként újraindította az átvitelt; emellett a macOS `Icon\r` mappa-ikon fájl is a szinkronlistába került.
- **Javítások:** 1 MiB-os chunkok csomagközi 45s timeouttal, `spawn_blocking` hashelés, `active_peers` duplikáció-védelem, azonnali Online státusz, élő sebesség/előrehaladás csík, `src/permissions.rs` mappaszintű ACL + jogosultsági UI + leírás, `Icon\r` kizárása és `Mutatás Finderben (⌃⌘T)` gomb.

## 7. Folytatható streaming, azonnali mappaátnevezés és 1-az-1 partnermappa (`v0.5.0`)
- **Kérés:** Mappaátnevezés hibájának javítása, Dropbox-szerű nagyfájl-streamelés (2 GB+ videókhoz), valamint olyan 1-az-1 csere-mappa, amely csak két kiválasztott gép között látszik.
- **Diagnosztizált hiba:** A `v0.4.0`-ban 1 MiB-ra növelt chunk méretet a régebbi `v0.3.0`-s kliens (`Kerek-Mac-Studio`) elutasította (`Frame length exceeds maximum 262144` → `closed by peer: 0`).
- **Megvalósítás (`v0.5.0`):**
  - **Visszafelé kompatibilis 256 KiB-os streamelés és bájt-offset folytatás (`.filepass-partial/`):** Megszakadt átvitel után pontosan a fogadott bájtszámtól folytatja a letöltést.
  - **Tartalomalapú (SHA-256) helyi áthelyezés és üres mappák szinkronja (`DirState`):** Átnevezett mappáknál a nagy fájlokat hálózati forgalom nélkül helyben mozgatja át és törli a kiürült régi mappát.
  - **1 kattintásos `🤝 1-az-1 csere mappa` + automatikus jogosultság-tükrözés (`scopes_for_peer`):** A felületen létrehozott kétfős mappa a partner gépen is zárt marad harmadik felek elől.

## 8. Óraeltérés-biztos szinkron (HLC), jogosultság-változás terjesztés és UI mappaátnevezés (`v0.5.1`)
- **Diagnosztizált okok (`state.json`, `peer_snapshots.json`, `filepass.log`):**
  1. Több gép közötti rendszeróra-eltérés (~2,5 perc `Istvan-MacBook-Air` és `Kerek-Mac-Studio` között) miatt egy mappaátnevezés/fájlmozgatás időbélyege régebbinek tűnt a társgépek tombstone/bejegyzés-idejénél, így a módosítás nem érvényesült vagy visszakerült.
  2. A korábban `selected_peers` módba zárt mappák későbbi módosításai (pl. `shared_all`-ra váltás) nem frissítették a partner gépen tárolt `permissions.json` szabályt.
- **Javítások (`v0.5.1`):** HLC logikai óra (`logical_clock_ms`) a [src/state.rs](file:///Users/everengine/Documents/AI/AIBootcamp/database/filepass/src/state.rs)-ben, időbélyegzett `FolderScopeUpdate` szinkron és `bump_folder_timestamps`, gyorsított `modified_ms`-ellenőrzött helyi mozgatás, valamint `✏️ Átnevezés` gomb + `POST /api/folders/rename` a felületen.

## 9. SkillPass.ID arculatú profi webes UI (`v0.5.2`)
- **Kérés:** *"Csináljunk egy profi designt https://skillpass.id/"*
- **Megvalósítás (`v0.5.2`):** A [src/dashboard.html](file:///Users/everengine/Documents/AI/AIBootcamp/database/filepass/src/dashboard.html) teljes vizuális újratervezése külső CDN-ek nélkül a `https://skillpass.id/` arculatára építve: világos alapértelmezett + sötét + rendszer téma, SkillPass.ID spektrum fejléccsík és lábléc, 4 KPI statisztikai kártya, szekciófülek, maszkolt szinkron kulcs, fájlszűrő kapszulák, valamint egyedi akadálymentes modális párbeszédablakok és toast-értesítések.


