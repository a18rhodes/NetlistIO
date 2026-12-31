#!/bin/bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

# Fetches the SKY130 hd cell library and picorv32, then synthesizes picorv32
# to sky130_fd_sc_hd cells with Yosys. Outputs land in ${WORK_DIR:-./work}.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK_DIR="$(mkdir -p "${WORK_DIR:-${SCRIPT_DIR}/work}" && cd "${WORK_DIR:-${SCRIPT_DIR}/work}" && pwd)"
cd "${WORK_DIR}"
sparse_clone() {
    local url="$1" dest="$2"
    shift 2
    if [ ! -d "${dest}/.git" ]; then
        git clone --quiet --depth 1 --filter=blob:none --sparse "${url}" "${dest}"
    fi
    git -C "${dest}" sparse-checkout set --no-cone "$@"
}
sparse_clone https://github.com/google/skywater-pdk-libs-sky130_fd_sc_hd sky130_fd_sc_hd '/cells/*/*.spice'
sparse_clone https://github.com/The-OpenROAD-Project/OpenROAD openroad '/test/sky130hd/sky130_fd_sc_hd__tt_025C_1v80.lib'
[ -d picorv32/.git ] || git clone --quiet --depth 1 https://github.com/YosysHQ/picorv32 picorv32
# Relative to WORK_DIR: Yosys splits its script on spaces, so an absolute path could break.
LIBERTY="openroad/test/sky130hd/sky130_fd_sc_hd__tt_025C_1v80.lib"
yosys -q -l synth.log -p "
read_verilog picorv32/picorv32.v
synth -top picorv32 -flatten
dfflibmap -liberty ${LIBERTY}
abc -liberty ${LIBERTY}
opt_clean -purge
hilomap -singleton -hicell sky130_fd_sc_hd__conb_1 HI -locell sky130_fd_sc_hd__conb_1 LO
opt_clean -purge
stat
write_json picorv32.json
" 2>/dev/null
echo "Synthesized netlist: ${WORK_DIR}/picorv32.json"
echo "Cell library:        ${WORK_DIR}/sky130_fd_sc_hd/cells"
