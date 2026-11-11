#include "doomstat.h"

extern char *mapnames[];

struct nak_doom_hud {
    const char *title;
    int kills;
    int total_kills;
    int items;
    int total_items;
    int secrets;
    int total_secrets;
    int level_tics;
};

struct nak_doom_hud nak_doom_read_hud(void)
{
    const player_t *player = &players[consoleplayer];
    struct nak_doom_hud hud = {
        .title = mapnames[(gameepisode - 1) * 9 + gamemap - 1],
        .kills = player->killcount,
        .total_kills = totalkills,
        .items = player->itemcount,
        .total_items = totalitems,
        .secrets = player->secretcount,
        .total_secrets = totalsecret,
        .level_tics = leveltime,
    };

    return hud;
}
