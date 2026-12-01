\ uc_dispatch.lp: the units of uc_tight.lp as a plain dispatch LP, with no integer column to probe
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3
Subject To
 demand: p_1 + p_2 + p_3 >= 350
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
End
