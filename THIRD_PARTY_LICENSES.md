# Third-party licenses

Lorem is licensed under GPL-3.0-or-later (see `LICENSE`). It includes or links the
following third-party components; all licenses are GPL-3.0 compatible.

## Rust crates

| Crate | License | Purpose |
|---|---|---|
| windows, windows-core (Microsoft) | MIT OR Apache-2.0 | Win32 / COM / WinRT bindings |
| symphonia (and symphonia-* sub-crates) | MPL-2.0 | Audio decoding |
| lofty | MIT OR Apache-2.0 | Tag reading and writing |
| rusqlite, libsqlite3-sys | MIT | SQLite bindings |
| SQLite (bundled amalgamation) | Public domain | Library database |
| rubato, realfft, rustfft | MIT | Resampling |
| ebur128 | MIT | EBU R128 loudness (ReplayGain scanner) |
| serde, serde_json, toml | MIT OR Apache-2.0 | Configuration and API parsing |
| cc, embed-resource (build only) | MIT OR Apache-2.0 | Build tooling |

Every crate compiled into the executable, with its copyright notices and license
texts, is listed under "License notices" below; all of them are under MIT,
Apache-2.0, BSD, Zlib, MPL-2.0 or Unlicense terms.

## Vendored C/C++ libraries (`third_party/`, compiled statically by `build.rs`)

| Library | Version | License | License file | Purpose |
|---|---|---|---|---|
| libopus (Xiph.Org Foundation, Skype Limited, et al.) | 1.5.2 | BSD-3-Clause | `third_party/opus/COPYING` | Opus decoding; encoder for test fixtures |
| WavPack (David Bryant / Conifer Software) | 5.9.0 | BSD-3-Clause ("BSD Software License") | `third_party/wavpack/COPYING` | WavPack decoding; encoder for test fixtures |
| Monkey's Audio SDK (Matthew T. Ashland) | 13.61 | Monkey's Audio License Agreement (3-clause BSD) | `third_party/mac/License.txt` | APE decoding; compressor for test fixtures |

Only the files needed for the build are kept (no programs, tests, documentation or
build systems). Sources:

* libopus: `https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz`
  (SHA-256 `65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1`); built as
  plain float C (no assembly, no intrinsics flags; DNN/DRED features off).
* WavPack: `https://github.com/dbry/WavPack/releases/download/5.9.0/wavpack-5.9.0.tar.xz`
  (SHA-256 `b5291bc4e6d69ebbd3da3800c5bf4a70f19bb92679b23e09b3b612c1e648d1ff`); built
  without assembly or threads, with DSD and legacy (pre-4.0) file support.
* Monkey's Audio SDK: `https://monkeysaudio.com/files/MAC_1361_SDK.zip`
  (SHA-256 `b733abc63555d5ae1cc70075a07d2ab1bd6527a6093c820382f82dd6a9dbd10c`); the
  `Source/MACLib` and needed `Source/Shared` files. Local change: in
  `Source/Shared/All.h` the Windows `DLLEXPORT` definition is wrapped in
  `#ifndef DLLEXPORT` so the static build can define it as empty (no symbols exported
  from the executable). Lorem's own C++ glue is `src/sys/ape_shim.cpp`.

## License notices

Generated from `cargo metadata` and the license files the crates ship. Where a crate
offers a choice of licenses, Lorem uses it under the MIT License (or Zlib, where that
is the only choice besides Apache-2.0). Lorem modifies none of these crates.

### Crates compiled into Lorem.exe

| Crate | Version | License | Used under |
|---|---|---|---|
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 | MIT |
| arrayvec | 0.7.9 | MIT OR Apache-2.0 | MIT |
| bitflags | 1.3.2 | MIT/Apache-2.0 | MIT |
| bitflags | 2.13.2 | MIT OR Apache-2.0 | MIT |
| bytemuck | 1.25.2 | Zlib OR Apache-2.0 OR MIT | MIT |
| byteorder | 1.5.1 | Unlicense OR MIT | MIT |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 | MIT |
| core_detect | 1.0.0 | MIT/Apache-2.0 | MIT |
| crc32fast | 1.5.6 | MIT OR Apache-2.0 | MIT |
| dasp_frame | 0.11.0 | MIT OR Apache-2.0 | MIT |
| dasp_sample | 0.11.0 | MIT OR Apache-2.0 | MIT |
| data-encoding | 2.11.1 | MIT | MIT |
| ebur128 | 0.1.11 | MIT | MIT |
| encoding_rs | 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause | MIT |
| equivalent | 1.0.3 | Apache-2.0 OR MIT | MIT |
| extended | 0.1.0 | MIT | MIT |
| fallible-iterator | 0.3.0 | MIT/Apache-2.0 | MIT |
| fallible-streaming-iterator | 0.1.9 | MIT/Apache-2.0 | MIT |
| flate2 | 1.1.11 | MIT OR Apache-2.0 | MIT |
| foldhash | 0.2.0 | Zlib | Zlib |
| hashbrown | 0.17.2 | MIT OR Apache-2.0 | MIT |
| hashlink | 0.12.3 | MIT OR Apache-2.0 | MIT |
| indexmap | 2.15.0 | Apache-2.0 OR MIT | MIT |
| itoa | 1.0.19 | MIT OR Apache-2.0 | MIT |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 | MIT |
| libsqlite3-sys | 0.40.0 | MIT | MIT |
| lofty | 0.21.1 | MIT OR Apache-2.0 | MIT |
| log | 0.4.35 | MIT OR Apache-2.0 | MIT |
| memchr | 2.8.4 | Unlicense OR MIT | MIT |
| miniz_oxide | 0.9.1 | MIT OR Zlib OR Apache-2.0 | MIT |
| num-complex | 0.4.6 | MIT OR Apache-2.0 | MIT |
| num-integer | 0.1.47 | MIT OR Apache-2.0 | MIT |
| num-traits | 0.2.19 | MIT OR Apache-2.0 | MIT |
| ogg_pager | 0.6.1 | MIT OR Apache-2.0 | MIT |
| primal-check | 0.3.4 | MIT OR Apache-2.0 | MIT |
| realfft | 3.5.1 | MIT | MIT |
| rubato | 0.15.0 | MIT | MIT |
| rusqlite | 0.43.0 | MIT | MIT |
| rustfft | 6.4.1 | MIT OR Apache-2.0 | MIT |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 | MIT |
| serde | 1.0.230 | MIT OR Apache-2.0 | MIT |
| serde_core | 1.0.230 | MIT OR Apache-2.0 | MIT |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | MIT |
| serde_spanned | 0.6.9 | MIT OR Apache-2.0 | MIT |
| simd-adler32 | 0.3.10 | MIT | MIT |
| simdutf8 | 0.1.5 | MIT OR Apache-2.0 | MIT |
| smallvec | 1.16.6 | MIT OR Apache-2.0 | MIT |
| strength_reduce | 0.2.4 | MIT OR Apache-2.0 | MIT |
| symphonia | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-bundle-flac | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-bundle-mp3 | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-codec-aac | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-codec-adpcm | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-codec-alac | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-codec-pcm | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-codec-vorbis | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-core | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-format-isomp4 | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-format-ogg | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-format-riff | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-metadata | 0.5.5 | MPL-2.0 | MPL-2.0 |
| symphonia-utils-xiph | 0.5.5 | MPL-2.0 | MPL-2.0 |
| toml | 0.8.23 | MIT OR Apache-2.0 | MIT |
| toml_datetime | 0.6.11 | MIT OR Apache-2.0 | MIT |
| toml_edit | 0.22.27 | MIT OR Apache-2.0 | MIT |
| toml_write | 0.1.2 | MIT OR Apache-2.0 | MIT |
| transpose | 0.2.3 | MIT OR Apache-2.0 | MIT |
| windows | 0.58.0 | MIT OR Apache-2.0 | MIT |
| windows-core | 0.58.0 | MIT OR Apache-2.0 | MIT |
| windows-result | 0.2.0 | MIT OR Apache-2.0 | MIT |
| windows-strings | 0.1.0 | MIT OR Apache-2.0 | MIT |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 | MIT |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 | MIT |
| winnow | 0.7.15 | MIT | MIT |
| zlib-rs | 0.6.9 | Zlib | Zlib |
| zmij | 1.0.23 | MIT | MIT |

Used only while compiling (procedural macros and their dependencies, not part of the
executable): lofty_attr 0.11.1 (MIT OR Apache-2.0), multiversion_no_op 1.0.0 (Apache-2.0 OR MIT), paste 1.0.15 (MIT OR Apache-2.0), proc-macro2 1.0.107 (MIT OR Apache-2.0), quote 1.0.47 (MIT OR Apache-2.0), serde_derive 1.0.230 (MIT OR Apache-2.0), syn 2.0.119 (MIT OR Apache-2.0), syn 3.0.10 (MIT OR Apache-2.0), unicode-ident 1.0.27 ((MIT OR Apache-2.0) AND Unicode-3.0), windows-implement 0.58.0 (MIT OR Apache-2.0), windows-interface 0.58.0 (MIT OR Apache-2.0).

### MIT License

Applies to the crates above marked "MIT". Copyright notices:

* adler2: Copyright (c) Jonas Schievink, oyvindln
* arrayvec: Copyright (c) Ulrik Sverdrup "bluss" 2015-2023
* bitflags: Copyright (c) 2014 The Rust Project Developers
* bytemuck: Copyright (c) 2019 Daniel "Lokathor" Gee.
* byteorder: Copyright (c) 2015 Andrew Gallant
* cfg-if: Copyright (c) 2014 Alex Crichton
* core_detect: Copyright (c) 2017-2020 The Rust Project Developers
* crc32fast: Copyright (c) 2018 Sam Rijs, Alex Crichton and contributors
* dasp_frame: Copyright (c) mitchmindtree
* dasp_sample: Copyright (c) mitchmindtree
* data-encoding: Copyright (c) 2015-2020 Julien Cretin
* data-encoding: Copyright (c) 2017-2020 Google Inc.
* ebur128: Copyright (c) 2011 Jan Kokemüller
* ebur128: Copyright (c) 2020 Sebastian Dröge <sebastian@centricular.com>
* encoding_rs: Copyright Mozilla Foundation
* equivalent: Copyright (c) 2016--2023
* extended: Copyright 2022 Dietrich Epp
* fallible-iterator: Copyright (c) 2015 The rust-openssl-verify Developers
* fallible-streaming-iterator: Copyright (c) 2016 The fallible-streaming-iterator Developers
* flate2: Copyright (c) 2014-2026 Alex Crichton
* hashbrown: Copyright (c) 2016 Amanieu d'Antras
* hashlink: Copyright (c) the hashlink developers
* indexmap: Copyright (c) 2016--2017
* itoa: Copyright (c) David Tolnay
* lazy_static: Copyright (c) Marvin Löbel
* libsqlite3-sys: Copyright (c) 2014 The rusqlite developers
* lofty: Copyright (c) Serial
* log: Copyright (c) 2014 The Rust Project Developers
* memchr: Copyright (c) 2015 Andrew Gallant
* miniz_oxide: Copyright 2013-2014 RAD Game Tools and Valve Software
* miniz_oxide: Copyright 2010-2014 Rich Geldreich and Tenacious Software LLC
* miniz_oxide: Copyright (c) 2017 Frommi
* miniz_oxide: Copyright (c) 2017-2024 oyvindln
* num-complex: Copyright (c) 2014 The Rust Project Developers
* num-integer: Copyright (c) 2014 The Rust Project Developers
* num-traits: Copyright (c) 2014 The Rust Project Developers
* ogg_pager: Copyright (c) Serial
* primal-check: Copyright (c) 2014 Huon Wilson
* realfft: Copyright (c) 2020 Henrik Enquist and RealFFT contributors
* rubato: Copyright (c) 2020 Henrik Enquist
* rusqlite: Copyright (c) 2014 The rusqlite developers
* rustfft: Copyright (c) 2015 The RustFFT Developers
* scopeguard: Copyright (c) 2016-2019 Ulrik Sverdrup "bluss" and scopeguard developers
* serde: Copyright (c) Erick Tryzelaar, David Tolnay
* serde_core: Copyright (c) Erick Tryzelaar, David Tolnay
* serde_json: Copyright (c) the serde_json developers
* serde_spanned: Copyright (c) Individual contributors
* simd-adler32: Copyright (c) [2021] [Marvin Countryman]
* simdutf8: Copyright (c) Hans Kratz
* smallvec: Copyright (c) 2018 The Servo Project Developers
* strength_reduce: Copyright (c) 2015 The RustFFT Developers
* toml: Copyright (c) Individual contributors
* toml_datetime: Copyright (c) Individual contributors
* toml_edit: Copyright (c) Individual contributors
* toml_write: Copyright (c) Individual contributors
* transpose: Copyright (c) 2022 The transpose Developers
* windows: Copyright (c) Microsoft Corporation.
* windows-core: Copyright (c) Microsoft Corporation.
* windows-result: Copyright (c) Microsoft Corporation.
* windows-strings: Copyright (c) Microsoft Corporation.
* windows-targets: Copyright (c) Microsoft Corporation.
* windows_x86_64_msvc: Copyright (c) Microsoft Corporation.
* winnow: Copyright (c) the winnow developers
* zmij: Copyright (c) David Tolnay

```
Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

### Zlib License

foldhash 0.2.0:

```
Copyright (c) 2024 Orson Peters

This software is provided 'as-is', without any express or implied warranty. In
no event will the authors be held liable for any damages arising from the use of
this software.

Permission is granted to anyone to use this software for any purpose, including
commercial applications, and to alter it and redistribute it freely, subject to
the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim
    that you wrote the original software. If you use this software in a product,
    an acknowledgment in the product documentation would be appreciated but is
    not required.

2. Altered source versions must be plainly marked as such, and must not be
    misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

zlib-rs 0.6.9:

```
(C) 2024 Trifecta Tech Foundation 

This software is provided 'as-is', without any express or implied
warranty. In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.

2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

### BSD-3-Clause: WHATWG Encoding Standard data in encoding_rs 0.8.44

```
Copyright © WHATWG (Apple, Google, Mozilla, Microsoft).

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### Mozilla Public License 2.0: Symphonia

The Symphonia crates (symphonia 0.5.5, symphonia-bundle-flac 0.5.5, symphonia-bundle-mp3 0.5.5, symphonia-codec-aac 0.5.5, symphonia-codec-adpcm 0.5.5, symphonia-codec-alac 0.5.5, symphonia-codec-pcm 0.5.5, symphonia-codec-vorbis 0.5.5, symphonia-core 0.5.5, symphonia-format-isomp4 0.5.5, symphonia-format-ogg 0.5.5, symphonia-format-riff 0.5.5, symphonia-metadata 0.5.5, symphonia-utils-xiph 0.5.5)
are used unmodified under the MPL-2.0. Copyright (c) the Project Symphonia
Developers. Their Source Code Form is available from crates.io and from
https://github.com/pdeljanov/Symphonia (tag v0.5.5).

```
Mozilla Public License Version 2.0
==================================

1. Definitions
--------------

1.1. "Contributor"
    means each individual or legal entity that creates, contributes to
    the creation of, or owns Covered Software.

1.2. "Contributor Version"
    means the combination of the Contributions of others (if any) used
    by a Contributor and that particular Contributor's Contribution.

1.3. "Contribution"
    means Covered Software of a particular Contributor.

1.4. "Covered Software"
    means Source Code Form to which the initial Contributor has attached
    the notice in Exhibit A, the Executable Form of such Source Code
    Form, and Modifications of such Source Code Form, in each case
    including portions thereof.

1.5. "Incompatible With Secondary Licenses"
    means

    (a) that the initial Contributor has attached the notice described
        in Exhibit B to the Covered Software; or

    (b) that the Covered Software was made available under the terms of
        version 1.1 or earlier of the License, but not also under the
        terms of a Secondary License.

1.6. "Executable Form"
    means any form of the work other than Source Code Form.

1.7. "Larger Work"
    means a work that combines Covered Software with other material, in
    a separate file or files, that is not Covered Software.

1.8. "License"
    means this document.

1.9. "Licensable"
    means having the right to grant, to the maximum extent possible,
    whether at the time of the initial grant or subsequently, any and
    all of the rights conveyed by this License.

1.10. "Modifications"
    means any of the following:

    (a) any file in Source Code Form that results from an addition to,
        deletion from, or modification of the contents of Covered
        Software; or

    (b) any new file in Source Code Form that contains any Covered
        Software.

1.11. "Patent Claims" of a Contributor
    means any patent claim(s), including without limitation, method,
    process, and apparatus claims, in any patent Licensable by such
    Contributor that would be infringed, but for the grant of the
    License, by the making, using, selling, offering for sale, having
    made, import, or transfer of either its Contributions or its
    Contributor Version.

1.12. "Secondary License"
    means either the GNU General Public License, Version 2.0, the GNU
    Lesser General Public License, Version 2.1, the GNU Affero General
    Public License, Version 3.0, or any later versions of those
    licenses.

1.13. "Source Code Form"
    means the form of the work preferred for making modifications.

1.14. "You" (or "Your")
    means an individual or a legal entity exercising rights under this
    License. For legal entities, "You" includes any entity that
    controls, is controlled by, or is under common control with You. For
    purposes of this definition, "control" means (a) the power, direct
    or indirect, to cause the direction or management of such entity,
    whether by contract or otherwise, or (b) ownership of more than
    fifty percent (50%) of the outstanding shares or beneficial
    ownership of such entity.

2. License Grants and Conditions
--------------------------------

2.1. Grants

Each Contributor hereby grants You a world-wide, royalty-free,
non-exclusive license:

(a) under intellectual property rights (other than patent or trademark)
    Licensable by such Contributor to use, reproduce, make available,
    modify, display, perform, distribute, and otherwise exploit its
    Contributions, either on an unmodified basis, with Modifications, or
    as part of a Larger Work; and

(b) under Patent Claims of such Contributor to make, use, sell, offer
    for sale, have made, import, and otherwise transfer either its
    Contributions or its Contributor Version.

2.2. Effective Date

The licenses granted in Section 2.1 with respect to any Contribution
become effective for each Contribution on the date the Contributor first
distributes such Contribution.

2.3. Limitations on Grant Scope

The licenses granted in this Section 2 are the only rights granted under
this License. No additional rights or licenses will be implied from the
distribution or licensing of Covered Software under this License.
Notwithstanding Section 2.1(b) above, no patent license is granted by a
Contributor:

(a) for any code that a Contributor has removed from Covered Software;
    or

(b) for infringements caused by: (i) Your and any other third party's
    modifications of Covered Software, or (ii) the combination of its
    Contributions with other software (except as part of its Contributor
    Version); or

(c) under Patent Claims infringed by Covered Software in the absence of
    its Contributions.

This License does not grant any rights in the trademarks, service marks,
or logos of any Contributor (except as may be necessary to comply with
the notice requirements in Section 3.4).

2.4. Subsequent Licenses

No Contributor makes additional grants as a result of Your choice to
distribute the Covered Software under a subsequent version of this
License (see Section 10.2) or under the terms of a Secondary License (if
permitted under the terms of Section 3.3).

2.5. Representation

Each Contributor represents that the Contributor believes its
Contributions are its original creation(s) or it has sufficient rights
to grant the rights to its Contributions conveyed by this License.

2.6. Fair Use

This License is not intended to limit any rights You have under
applicable copyright doctrines of fair use, fair dealing, or other
equivalents.

2.7. Conditions

Sections 3.1, 3.2, 3.3, and 3.4 are conditions of the licenses granted
in Section 2.1.

3. Responsibilities
-------------------

3.1. Distribution of Source Form

All distribution of Covered Software in Source Code Form, including any
Modifications that You create or to which You contribute, must be under
the terms of this License. You must inform recipients that the Source
Code Form of the Covered Software is governed by the terms of this
License, and how they can obtain a copy of this License. You may not
attempt to alter or restrict the recipients' rights in the Source Code
Form.

3.2. Distribution of Executable Form

If You distribute Covered Software in Executable Form then:

(a) such Covered Software must also be made available in Source Code
    Form, as described in Section 3.1, and You must inform recipients of
    the Executable Form how they can obtain a copy of such Source Code
    Form by reasonable means in a timely manner, at a charge no more
    than the cost of distribution to the recipient; and

(b) You may distribute such Executable Form under the terms of this
    License, or sublicense it under different terms, provided that the
    license for the Executable Form does not attempt to limit or alter
    the recipients' rights in the Source Code Form under this License.

3.3. Distribution of a Larger Work

You may create and distribute a Larger Work under terms of Your choice,
provided that You also comply with the requirements of this License for
the Covered Software. If the Larger Work is a combination of Covered
Software with a work governed by one or more Secondary Licenses, and the
Covered Software is not Incompatible With Secondary Licenses, this
License permits You to additionally distribute such Covered Software
under the terms of such Secondary License(s), so that the recipient of
the Larger Work may, at their option, further distribute the Covered
Software under the terms of either this License or such Secondary
License(s).

3.4. Notices

You may not remove or alter the substance of any license notices
(including copyright notices, patent notices, disclaimers of warranty,
or limitations of liability) contained within the Source Code Form of
the Covered Software, except that You may alter any license notices to
the extent required to remedy known factual inaccuracies.

3.5. Application of Additional Terms

You may choose to offer, and to charge a fee for, warranty, support,
indemnity or liability obligations to one or more recipients of Covered
Software. However, You may do so only on Your own behalf, and not on
behalf of any Contributor. You must make it absolutely clear that any
such warranty, support, indemnity, or liability obligation is offered by
You alone, and You hereby agree to indemnify every Contributor for any
liability incurred by such Contributor as a result of warranty, support,
indemnity or liability terms You offer. You may include additional
disclaimers of warranty and limitations of liability specific to any
jurisdiction.

4. Inability to Comply Due to Statute or Regulation
---------------------------------------------------

If it is impossible for You to comply with any of the terms of this
License with respect to some or all of the Covered Software due to
statute, judicial order, or regulation then You must: (a) comply with
the terms of this License to the maximum extent possible; and (b)
describe the limitations and the code they affect. Such description must
be placed in a text file included with all distributions of the Covered
Software under this License. Except to the extent prohibited by statute
or regulation, such description must be sufficiently detailed for a
recipient of ordinary skill to be able to understand it.

5. Termination
--------------

5.1. The rights granted under this License will terminate automatically
if You fail to comply with any of its terms. However, if You become
compliant, then the rights granted under this License from a particular
Contributor are reinstated (a) provisionally, unless and until such
Contributor explicitly and finally terminates Your grants, and (b) on an
ongoing basis, if such Contributor fails to notify You of the
non-compliance by some reasonable means prior to 60 days after You have
come back into compliance. Moreover, Your grants from a particular
Contributor are reinstated on an ongoing basis if such Contributor
notifies You of the non-compliance by some reasonable means, this is the
first time You have received notice of non-compliance with this License
from such Contributor, and You become compliant prior to 30 days after
Your receipt of the notice.

5.2. If You initiate litigation against any entity by asserting a patent
infringement claim (excluding declaratory judgment actions,
counter-claims, and cross-claims) alleging that a Contributor Version
directly or indirectly infringes any patent, then the rights granted to
You by any and all Contributors for the Covered Software under Section
2.1 of this License shall terminate.

5.3. In the event of termination under Sections 5.1 or 5.2 above, all
end user license agreements (excluding distributors and resellers) which
have been validly granted by You or Your distributors under this License
prior to termination shall survive termination.

************************************************************************
*                                                                      *
*  6. Disclaimer of Warranty                                           *
*  -------------------------                                           *
*                                                                      *
*  Covered Software is provided under this License on an "as is"       *
*  basis, without warranty of any kind, either expressed, implied, or  *
*  statutory, including, without limitation, warranties that the       *
*  Covered Software is free of defects, merchantable, fit for a        *
*  particular purpose or non-infringing. The entire risk as to the     *
*  quality and performance of the Covered Software is with You.        *
*  Should any Covered Software prove defective in any respect, You     *
*  (not any Contributor) assume the cost of any necessary servicing,   *
*  repair, or correction. This disclaimer of warranty constitutes an   *
*  essential part of this License. No use of any Covered Software is   *
*  authorized under this License except under this disclaimer.         *
*                                                                      *
************************************************************************

************************************************************************
*                                                                      *
*  7. Limitation of Liability                                          *
*  --------------------------                                          *
*                                                                      *
*  Under no circumstances and under no legal theory, whether tort      *
*  (including negligence), contract, or otherwise, shall any           *
*  Contributor, or anyone who distributes Covered Software as          *
*  permitted above, be liable to You for any direct, indirect,         *
*  special, incidental, or consequential damages of any character      *
*  including, without limitation, damages for lost profits, loss of    *
*  goodwill, work stoppage, computer failure or malfunction, or any    *
*  and all other commercial damages or losses, even if such party      *
*  shall have been informed of the possibility of such damages. This   *
*  limitation of liability shall not apply to liability for death or   *
*  personal injury resulting from such party's negligence to the       *
*  extent applicable law prohibits such limitation. Some               *
*  jurisdictions do not allow the exclusion or limitation of           *
*  incidental or consequential damages, so this exclusion and          *
*  limitation may not apply to You.                                    *
*                                                                      *
************************************************************************

8. Litigation
-------------

Any litigation relating to this License may be brought only in the
courts of a jurisdiction where the defendant maintains its principal
place of business and such litigation shall be governed by laws of that
jurisdiction, without reference to its conflict-of-law provisions.
Nothing in this Section shall prevent a party's ability to bring
cross-claims or counter-claims.

9. Miscellaneous
----------------

This License represents the complete agreement concerning the subject
matter hereof. If any provision of this License is held to be
unenforceable, such provision shall be reformed only to the extent
necessary to make it enforceable. Any law or regulation which provides
that the language of a contract shall be construed against the drafter
shall not be used to construe this License against a Contributor.

10. Versions of the License
---------------------------

10.1. New Versions

Mozilla Foundation is the license steward. Except as provided in Section
10.3, no one other than the license steward has the right to modify or
publish new versions of this License. Each version will be given a
distinguishing version number.

10.2. Effect of New Versions

You may distribute the Covered Software under the terms of the version
of the License under which You originally received the Covered Software,
or under the terms of any subsequent version published by the license
steward.

10.3. Modified Versions

If you create software not governed by this License, and you want to
create a new license for such software, you may create and use a
modified version of this License if you rename the license and remove
any references to the name of the license steward (except to note that
such modified license differs from this License).

10.4. Distributing Source Code Form that is Incompatible With Secondary
Licenses

If You choose to distribute Source Code Form that is Incompatible With
Secondary Licenses under the terms of this version of the License, the
notice described in Exhibit B of this License must be attached.

Exhibit A - Source Code Form License Notice
-------------------------------------------

  This Source Code Form is subject to the terms of the Mozilla Public
  License, v. 2.0. If a copy of the MPL was not distributed with this
  file, You can obtain one at http://mozilla.org/MPL/2.0/.

If it is not possible or desirable to put the notice in a particular
file, then You may include the notice in a location (such as a LICENSE
file in a relevant directory) where a recipient would be likely to look
for such a notice.

You may add additional accurate notices of copyright ownership.

Exhibit B - "Incompatible With Secondary Licenses" Notice
---------------------------------------------------------

  This Source Code Form is "Incompatible With Secondary Licenses", as
  defined by the Mozilla Public License, v. 2.0.
```

### libopus 1.5.2 (`third_party/opus/COPYING`)

```
Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
                    Jean-Marc Valin, Timothy B. Terriberry,
                    CSIRO, Gregory Maxwell, Mark Borgerding,
                    Erik de Castro Lopo, Mozilla, Amazon

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of Internet Society, IETF or IETF Trust, nor the
names of specific contributors, may be used to endorse or promote
products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

Opus is subject to the royalty-free patent licenses which are
specified at:

Xiph.Org Foundation:
https://datatracker.ietf.org/ipr/1524/

Microsoft Corporation:
https://datatracker.ietf.org/ipr/1914/

Broadcom Corporation:
https://datatracker.ietf.org/ipr/1526/
```

### WavPack 5.9.0 (`third_party/wavpack/COPYING`)

```
                  Copyright (c) 1998 - 2025 David Bryant
                          All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

    * Redistributions of source code must retain the above copyright notice,
      this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright notice,
      this list of conditions and the following disclaimer in the
      documentation and/or other materials provided with the distribution.
    * Neither the name of the copyright holder nor the names of its
      contributors may be used to endorse or promote products derived from
      this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED. IN NO EVENT SHALL THE REGENTS OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### Monkey's Audio SDK 13.61 (`third_party/mac/License.txt`)

```
Monkey's Audio License Agreement (3 clause BSD)

Copyright 2000-2027 Matthew T. Ashland. All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1) Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
2) Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
3) Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE REGENTS OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### SQLite

The SQLite amalgamation bundled by libsqlite3-sys is in the public domain
(https://www.sqlite.org/copyright.html).
