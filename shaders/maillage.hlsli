// Ce que l'étape d'amplification et le mesh shader du pipeline « maillage » partagent.

cbuffer Camera : register(b0)
{
    float4x4 VueProjection;
    float4 Plans[6];
    uint NombreDalles;
};

// Un terrain découpé en dalles carrées, chacune tenue dans une sphère.
struct Dalle
{
    float3 centre;
    float rayon;
};

StructuredBuffer<Dalle> Dalles : register(t0);

// Ce que l'étape d'amplification passe au mesh shader : les dalles à dessiner.
struct Charge
{
    uint dalles[32];
};
