\ uc_bounded.lp: uc_unbounded.lp with up bounded by the ramp the plant can really make
Minimize
 cost: 30 p_1 + 35 p_2 + 500 u_1 + 400 u_2 + 2 up + 2 down
Subject To
 demand: p_1 + p_2 >= 200
 cap_1: p_1 - 300 u_1 <= 0
 cap_2: p_2 - 250 u_2 <= 0
 swing: up - down - 5000 w <= 0
 track: up - down - p_1 = -50
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= up <= 300
Binary
 u_1 u_2 w
End
