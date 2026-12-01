\ uc_flipped_tight.lp: uc_flipped.lp with M and the right-hand side both set to the unit capacity
Minimize
 cost: 30 p_1 + 32 p_2 + 35 p_3 + 500 off_1 + 450 off_2 + 400 off_3
Subject To
 demand: p_1 + p_2 + p_3 >= 350
 cap_1: p_1 + 300 off_1 <= 300
 cap_2: p_2 + 250 off_2 <= 250
 cap_3: p_3 + 200 off_3 <= 200
Bounds
 0 <= p_1 <= 300
 0 <= p_2 <= 250
 0 <= p_3 <= 200
Binary
 off_1 off_2 off_3
End
