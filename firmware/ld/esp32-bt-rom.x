/* ROM functions that esp-radio's BT controller (libbtdm_app) calls but esp-rom-sys 0.1.5's
 * esp32.rom.ld doesn't list. Addresses from ESP-IDF master,
 * components/esp_rom/esp32/ld/esp32.rom.ld. PROVIDE: ignored if defined elsewhere. */
PROVIDE ( ld_pscan_evt_start_cbk = 0x4003e924 );
PROVIDE ( ld_iscan_evt_start_cbk = 0x4003b58c );
PROVIDE ( ld_page_evt_start_cbk = 0x4003cf40 );
