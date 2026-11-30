# FilePass — Promptok és tervezési napló

Ez a fájl dokumentálja a projektet létrehozó kéréseket és a műszaki döntéseket.

## 1. Kiinduló P2P koncepció (`p2p-sync`)
> Kérlek, készíts nekem egy peer-to-peer fájlmegosztót, amit egy .env fájlon keresztül két gép között peer-to-peer tudok megosztani titkosított csatornán keresztül. Tehát az a lényeg, hogy két gépre feltelepítek egy alkalmazást, és ez a két gép csak egymással kommunikál, és a fájlokat áttölti, szinkronizálja ugyanaz a két gép között. A Rustban írd meg ezt a kis mini alkalmazást. Első körben legyen optimalizálva a forrásfájl, a munkafájlok, mindent tedd bele ebbe a mappába, hogy lássam mellette, hogy hogyan dolgozom, hogyan működsz, és a promptokat is mindent mentsünk le hozzá, és a kész programot is csak telepíteni lehessen.

## 2. Internetes P2P, telepítő, macOS menüsáv ikon, `filepass` (`skillpass-id/filepass`)
> interneten keresztül kellene, hogy működjön és legyen egy egyszerű telepítő
> legyen a neve: filepass ez menjen fel githubra, letölt egy .sh fájlt ami letölti gitről a fájlokat és ne kelljen compilolni hanem a lefordiított legyen, az első indításnál generál egy kódot, ami a kulcs lesz és a másiknál is meg kell adni.
> egyszerű legyen, az a lényeg, és akár több gépen is lehessen a cél, azt a kódot be tudják állítani és minden gépen, ahova az telepítve van azonos legyen a gépen a mappa és fusson a héttérben, minden gépinduláskor induljon el, minimális gépigénye legyen legyen fent egy pici iconja a mac gépen fent a felső tálcán
> ennek legyen az iconja
> https://skillpass.id/
>
> később tovább fogjuk fejleszteni és skillpass.id authal be lehet lépni és a fiókon kersztül lehet telepíteni, de ez a jövő

## 3. Tisztázott működési döntések
- **GitHub repó:** `skillpass-id/filepass` (publikus, így a `curl | sh` telepítő bárhol bejelentkezés nélkül működik).
- **Törlések kezelése:** Teljes tükör-szinkron biztonságos kukával (`<SYNC_DIR>/.filepass-trash/<időbélyeg>/`), így egyetlen fájl sem vész el véletlenül.

## 4. Architektúra összefoglaló
1. **Hálózati réteg (`iroh` 1.5):** QUIC titkosított kapcsolat `presets::N0` segítségével (DNS/Pkarr alapú discovery + NAT hole-punching + nyilvános relay fallback), így dinamikus IP vagy NAT mögött lévő gépek is elérik egymást az interneten.
2. **Kulcs alapú szoba-zár (`src/auth.rs`):**
   - Az első gép `FP-XXXX-XXXX-XXXX-XXXX-XXXX` formátumú, 100 bit entrópiájú kulcsot generál és `host` szerepkörrel indul (determinisztikus `EndpointId` a kulcsból származtatva).
   - A további gépek ugyanazzal a kulccsal automatikusan megtalálják a `host`-ot, és a kapcsolat nyitásakor kölcsönös `Hello`/`HelloAck` MAC ellenőrzéssel bizonyítják a kulcs birtoklását; a társgépek listája (`peers.json`) gossip úton szétterjed.
3. **Alacsony erőforrás-igény (`src/state.rs`, `src/engine.rs`, `src/protocol.rs`):**
   - Fájlfigyelő (`notify`) + cache-elt SHA-256 hash-ek (csak méret/módosítási idő változásakor számol újra hash-t).
   - 256 KiB-os streamelt fájlátvitel atomikus `.filepass_tmp` írással.
4. **macOS felső tálca ikon (`src/tray.rs`):**
   - `winit` `ActivationPolicy::Accessory` (nincs Dock ikon) + `tray-icon` a `https://skillpass.id/icon.png` 44×44 Retina ikonnal.
5. **Telepítés és CI/CD (`install.sh`, `.github/workflows/release.yml`):**
   - GitHub Actions automatikusan előfordítja a binárisokat `aarch64-apple-darwin`, `x86_64-apple-darwin` és `x86_64-unknown-linux-gnu` célokra, az `install.sh` pedig letölti, beállítja a `.env`-t és aktiválja az automatikus indulást (`LaunchAgent` / `systemd --user`).
