using System.Text.Json;
using System.Text.Json.Nodes;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 契约样本：与 Rust 侧读同一批 JSON，验证两份实现的字段名与语义一致。
/// </summary>
/// <remarks>
/// 断言与 <c>shared/peerline-protocol/tests/fixtures.rs</c> 对齐：
/// 能解、能原样编回、类型覆盖完整。样本随测试输出复制（见 csproj），不依赖仓库相对路径。
/// </remarks>
public sealed class ContractTests
{
    [Fact]
    public void ControlFixturesRoundTrip() => CheckFixtures("control", 1, 19, expectedCount: 19);

    [Fact]
    public void P2pFixturesRoundTrip() => CheckFixtures("p2p", 20, 49, expectedCount: 11);

    private static void CheckFixtures(string directoryName, int minType, int maxType, int expectedCount)
    {
        var directory = Path.Combine(AppContext.BaseDirectory, "fixtures", directoryName);
        Assert.True(Directory.Exists(directory), $"缺少样本目录：{directory}");

        var files = Directory.GetFiles(directory, "*.json");
        Assert.NotEmpty(files);

        var seen = new HashSet<MessageType>();

        foreach (var file in files)
        {
            using var document = JsonDocument.Parse(File.ReadAllBytes(file));
            var rawType = document.RootElement.GetProperty("type").GetInt32();
            Assert.InRange(rawType, minType, maxType);

            var type = (MessageType)rawType;
            var bodyElement = document.RootElement.GetProperty("body");
            var bodyBytes = JsonSerializer.SerializeToUtf8Bytes(bodyElement);

            var decoded = MessageCodec.Decode(type, bodyBytes);
            Assert.NotNull(decoded);
            Assert.Equal(type, decoded.Type);

            var expected = StripNulls(JsonNode.Parse(bodyBytes));
            var actual = StripNulls(JsonNode.Parse(MessageCodec.Encode(decoded)));

            Assert.True(
                JsonNode.DeepEquals(expected, actual),
                $"{Path.GetFileName(file)} 往返后语义不一致");

            seen.Add(type);
        }

        Assert.Equal(expectedCount, seen.Count);

        var expectedTypes = Enum.GetValues<MessageType>()
            .Where(t => (byte)t >= minType && (byte)t <= maxType && t != MessageType.FileChunk)
            .ToHashSet();

        Assert.True(
            expectedTypes.SetEquals(seen),
            $"{directoryName} 样本未覆盖：{string.Join(", ", expectedTypes.Except(seen))}");
    }

    /// <summary>
    /// 可选字段写 <c>null</c> 与整条省略在协议里等价（两侧反序列化都按默认值处理），
    /// 因此比较前重建一份去掉 <c>null</c> 成员的副本。
    /// </summary>
    private static JsonNode? StripNulls(JsonNode? node)
    {
        switch (node)
        {
            case JsonObject obj:
            {
                var result = new JsonObject();
                foreach (var (key, value) in obj)
                {
                    if (value is null)
                    {
                        continue;
                    }

                    result[key] = StripNulls(value);
                }

                return result;
            }

            case JsonArray array:
            {
                var result = new JsonArray();
                foreach (var item in array)
                {
                    result.Add(StripNulls(item));
                }

                return result;
            }

            // 标量节点自带父节点，必须克隆后才能挂到新容器上。
            default:
                return node?.DeepClone();
        }
    }
}
