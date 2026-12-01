\ uc_infeasible.lp: demand of 900 MW against 750 MW of installed capacity
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3 + 500 u_1 + 450 u_2 + 400 u_3
Subject To
 demand: p_1 + p_2 + p_3 >= 900
 cap_1: p_1 - 300 u_1 <= 0
 cap_2: p_2 - 250 u_2 <= 0
 cap_3: p_3 - 200 u_3 <= 0
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
Binary
 u_1 u_2 u_3
End
