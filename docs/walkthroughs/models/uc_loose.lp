\ uc_loose.lp: four units, one period, every capacity link uses M = 2000
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3 + 41 p_4 + 500 u_1 + 450 u_2 + 400 u_3 + 300 u_4
Subject To
 demand: p_1 + p_2 + p_3 + p_4 >= 350
 cap_1: p_1 - 2000 u_1 <= 0
 cap_2: p_2 - 2000 u_2 <= 0
 cap_3: p_3 - 2000 u_3 <= 0
 cap_4: p_4 - 2000 u_4 <= 0
 min_1: p_1 - 100 u_1 >= 0
 min_2: p_2 - 80 u_2 >= 0
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
 0 <= p_4 <= 150
Binary
 u_1 u_2 u_3 u_4
End
