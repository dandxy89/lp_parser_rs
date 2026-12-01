\ uc_regressed.lp: uc_tight.lp after two edits, a loosened cap_2 and a new ramp limit
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3 + 41 p_4 + 500 u_1 + 450 u_2 + 400 u_3 + 300 u_4 + 2 up + 2 down
Subject To
 swing: up - down - 5000 w <= 0
 track: up - down - p_1 = -50
 demand: p_1 + p_2 + p_3 + p_4 >= 350
 cap_1: p_1 - 300 u_1 <= 0
 cap_2: p_2 - 1200 u_2 <= 0
 cap_3: p_3 - 200 u_3 <= 0
 cap_4: p_4 - 150 u_4 <= 0
 min_1: p_1 - 100 u_1 >= 0
 min_2: p_2 - 80 u_2 >= 0
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
 0 <= p_4 <= 150
Binary
 u_1 u_2 u_3 u_4 w
End
